use super::{
    BridgeControlAssembler, DecodedAccessUnitPcm, DecodedJocAccessUnitPcm, DecodedPayloadFrame,
    DownmixPolicy, FINAL_LINKED_GAIN_BLOCK_SAMPLES, FinalLinkedGain, FinalLinkedGainError,
    JocSpatialBridge, JocSpatialFrameBridge, JocSpatialOperatorScope, JocSpatialOperatorState,
    OpenJocError, PendingRenderFrame, ReconstructionBasis, ReconstructionOutputTimeline,
    RenderedBlock, SemanticChannelLayout, SpeakerLayout, SpeakerRenderer, VecDeque,
    add_stereo_base_downmix, base_coordinate, flat7_speaker,
};
use openjoc_scene::{ProgrammeAnchor, SpeakerLabel};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SpeakerPanning {
    Automatic,
    Objects,
    Legacy,
    Phase,
}

impl SpeakerPanning {
    fn for_output(physical_speakers: bool, setting: Option<&std::ffi::OsStr>) -> Self {
        if flat7_speaker::phase_panning_requested(setting) {
            return Self::Phase;
        }
        if !physical_speakers {
            return Self::Legacy;
        }
        match setting.and_then(std::ffi::OsStr::to_str) {
            Some("objects") => Self::Objects,
            Some("legacy" | "bed") => Self::Legacy,
            _ => Self::Automatic,
        }
    }

    fn uses_legacy_presentation(self) -> bool {
        matches!(self, Self::Legacy | Self::Phase)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ObjectRowBinding {
    Decoded,
    CarrierPoints,
}

/// Copies a decoded plane into a reusable buffer and applies the frame's
/// calibration in place.
fn load_plane(scratch: &mut Vec<Vec<f64>>, source: &[Vec<f64>], base: &DecodedAccessUnitPcm) {
    scratch.truncate(source.len());
    scratch.resize_with(source.len(), Vec::new);
    for (destination, row) in scratch.iter_mut().zip(source) {
        destination.clear();
        destination.extend_from_slice(row);
        base.apply_dialnorm_to_samples(destination);
    }
}

impl SpeakerRenderer {
    pub(super) fn new_with_linked_gain(
        layout: SpeakerLayout,
        downmix_policy: DownmixPolicy,
        reference_screen: Option<super::ReferenceScreen>,
        linked_gain_enabled: bool,
        physical_speakers: bool,
    ) -> Self {
        let dimensions = layout.spatial().coordinate_dimension_count();
        let panning_policy = SpeakerPanning::for_output(
            physical_speakers,
            std::env::var_os("OPENJOC_POINT_PANNING").as_deref(),
        );
        Self {
            reference_screen,
            assembler: BridgeControlAssembler::new_with_base_projection(
                64,
                dimensions,
                !layout.is_stereo() && panning_policy != SpeakerPanning::Objects,
            ),
            frame_bridge: JocSpatialFrameBridge,
            bridge: JocSpatialBridge::new(),
            layout,
            expected_coordinates: None,
            next_input_frame: 0,
            expected_frame: 0,
            expected_sample: 0,
            timeline: ReconstructionOutputTimeline::new(),
            pending_frames: VecDeque::new(),
            base_coordinates: None,
            downmix_policy,
            final_linked_gain: None,
            linked_gain_enabled,
            common_profile_stereo_enabled: physical_speakers,
            panning_policy,
            render_decoded_objects: false,
            flat7_point: None,
            flat7_row_scratch: Vec::new(),
            flat7_quadrature_scratch: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            render_timing: super::render_timing::SpeakerTimingState::default(),
        }
    }

    pub(super) fn qmf_latency_samples(&self) -> usize {
        self.timeline.active_qmf_latency_samples()
    }

    /// Returns the admitted spatial-operator scope for this stream.
    ///
    /// Only a stream that actually rendered through the Flat7 point
    /// presentation claims the resolved scope; everything else stays
    /// unresolved.
    pub(super) fn spatial_operator_state(&self) -> JocSpatialOperatorState {
        match self.flat7_point {
            Some(_) => JocSpatialOperatorState::resolved(
                JocSpatialOperatorScope::LegacyCarrierPointPresentation,
            ),
            None => JocSpatialOperatorState::current(),
        }
    }

    pub(super) fn layout_info(&self) -> SemanticChannelLayout {
        self.layout.semantic_channel_layout()
    }

    fn uses_compatibility_stereo(&self, frame: &DecodedPayloadFrame) -> bool {
        self.common_profile_stereo_enabled
            && self.panning_policy != SpeakerPanning::Objects
            && self.layout.is_stereo()
            && frame.uses_i0_compatibility_stereo()
    }

    pub(super) fn render_frame_aligned(
        &mut self,
        frame: &DecodedPayloadFrame,
        pcm_planes: &DecodedJocAccessUnitPcm,
        splice_tail: Option<&ReconstructionBasis>,
    ) -> Result<Vec<RenderedBlock>, OpenJocError> {
        let base = &pcm_planes.joc_input_pcm;
        let mut rendered = Vec::new();
        if frame.frame_index != self.next_input_frame {
            return Err(OpenJocError::Render(format!(
                "expected input frame {}, received {}",
                self.next_input_frame, frame.frame_index
            )));
        }
        if frame.decoded.state_reset {
            if let Some(tail) = splice_tail.filter(|_| self.flat7_point.is_none()) {
                let aligned = self.timeline.finish(tail)?;
                rendered = self.render_aligned_outputs(aligned)?;
            }
            self.assembler.finish_epoch()?;
            self.timeline.reset();
            self.pending_frames.clear();
            self.assembler.reset();
            self.bridge.reset();
            self.render_decoded_objects = false;
            self.flat7_point = None;
            // The in-band splice resets reconstruction and spatial state,
            // not the contiguous output limiter's lookahead.
            if let (None, Some(linked_gain)) = (splice_tail, self.final_linked_gain.as_mut()) {
                linked_gain.reset();
            }
            self.base_coordinates = None;
            self.expected_coordinates = None;
            self.expected_frame = frame.frame_index;
            self.expected_sample = frame.sample_range.start_sample;
        }
        let base_coordinates = base
            .channel_locations
            .iter()
            .copied()
            .map(base_coordinate)
            .collect::<Result<Vec<_>, _>>()?;
        self.timeline.set_flat7_qmf(frame.uses_flat7_qmf())?;
        let common_binding = frame.admitted_decoded_joc_binding().is_some();
        // A causal presentation and the aligned bridge own different clocks.
        // Once the bridge queues its first AU, keep its timeline until a splice.
        let can_start_causal = self.base_coordinates.is_none()
            && (splice_tail.is_none() || self.final_linked_gain.is_none())
            && flat7_speaker::point_layout(&self.layout).is_some();
        let flat7_rows = frame.uses_flat7_qmf()
            && frame.decoded.reconstruction_basis.rows.len() == 15
            && base.lfe.is_some();
        // On a height target the causal floor renderer cannot own this 5.X +
        // Phase point presentation. Its rows already contain the programme;
        // use the same exclusive row ownership on the spatial projector instead
        // of adding the implicit compatibility downmix to those rows.
        let phase_height_points = self.panning_policy == SpeakerPanning::Automatic
            && !common_binding
            && frame.joc.header.downmix_index == 3
            && frame.sample_rate == 48_000
            && frame.sample_range.len() == 1536
            && frame.decoded.reconstruction_basis.rows.len() == 15
            && base.lfe.is_some()
            && pcm_planes.compatibility_pcm.lfe.is_some()
            // Presets have no caller-provided speaker coordinates.
            && self.layout.channel_coordinates().is_empty()
            && !self.layout.is_system_h()
            && self
                .layout
                .spatial()
                .topology()
                .layers
                .iter()
                .any(|layer| layer.z > 0.0);
        let point_rows = flat7_rows || phase_height_points;
        let use_legacy = self.panning_policy.uses_legacy_presentation();
        #[cfg(not(target_arch = "wasm32"))]
        let point_start =
            super::decode_timing::start(self.render_timing.enabled && can_start_causal);
        let point_event = if (point_rows || can_start_causal) && (use_legacy || !common_binding) {
            flat7_speaker::point_event(frame, self.reference_screen)
        } else {
            None
        };
        // This ownership is proven for complete AU-aligned phase-point updates,
        // not for the part of an AU preceding a delayed update.
        let complete_points = point_event.as_ref().is_some_and(|event| {
            !phase_height_points
                || usize::try_from(frame.sample_range.start_sample) == Ok(event.start_sample)
        });
        let object_binding = if common_binding {
            Some(ObjectRowBinding::Decoded)
        } else if point_rows && (complete_points || self.retains_carrier_points(frame)) {
            Some(ObjectRowBinding::CarrierPoints)
        } else {
            None
        };
        if self.panning_policy == SpeakerPanning::Objects && object_binding.is_none() {
            return Err(OpenJocError::Unsupported(format!(
                "object panning requires a decoded JOC/OAMD object binding or a Flat7 point presentation at frame {}",
                frame.frame_index
            )));
        }
        // I0 has no LFE, but the assembled JOC input does. A leading RcLfe
        // anchor does not grant a binding to the remaining dynamic rows.
        let dependent_channels_only = self.panning_policy == SpeakerPanning::Automatic
            && object_binding.is_none()
            && base.lfe.is_some()
            && pcm_planes.compatibility_pcm.lfe.is_none()
            && matches!(
                frame.programme_layout.bindings.first().map(|b| b.anchor),
                Some(ProgrammeAnchor::Speaker(SpeakerLabel::RcLfe))
            )
            && frame
                .programme_layout
                .validate_joc_output(frame.decoded.reconstruction_basis.rows.len())
                .is_ok();
        // Never switch clocks mid-presentation. A splice clears flat7_point.
        let start_unbound = object_binding.is_none() && !dependent_channels_only;
        if can_start_causal && (use_legacy || start_unbound || self.flat7_point.is_some()) {
            if let Some(event) = point_event.as_ref() {
                #[cfg(not(target_arch = "wasm32"))]
                if let Some(elapsed) = super::decode_timing::finish(point_start) {
                    self.render_timing.bridge_control_assembly += elapsed;
                }
                let block = self.render_flat7_point_block(frame, base, event)?;
                self.next_input_frame = self.next_input_frame.saturating_add(1);
                rendered.push(block);
                return Ok(rendered);
            }
            if self.flat7_point.is_some() {
                return Err(OpenJocError::Render(
                    "the Flat7 point presentation lost its per-lane point update".to_owned(),
                ));
            }
        }
        let aligned = self.timeline.push_frame(
            frame.frame_index,
            frame.sample_rate,
            frame.sample_range.start_sample,
            frame.sample_range.end_sample,
            &base.channels,
            &frame.decoded.reconstruction_basis,
            base.lfe.as_deref(),
            false,
        )?;
        self.pending_frames.push_back(PendingRenderFrame {
            frame: frame.clone(),
            object_binding,
            dependent_channels_only,
            channel_locations: base.channel_locations.clone(),
            lfe_location: base.lfe_location,
            downmix: base.downmix,
            dialnorm: base.dialnorm,
            dialnorm_segments: base.dialnorm_segments.clone(),
            compatibility_pcm: self
                .uses_compatibility_stereo(frame)
                .then(|| pcm_planes.compatibility_pcm.clone()),
        });
        self.next_input_frame = self.next_input_frame.saturating_add(1);
        if let Some(previous) = &self.base_coordinates {
            if previous != &base_coordinates {
                return Err(OpenJocError::Render(
                    "Base channel topology changed within a stream".to_owned(),
                ));
            }
        } else {
            self.base_coordinates = Some(base_coordinates);
        }
        rendered.extend(self.render_aligned_outputs(aligned)?);
        Ok(rendered)
    }

    /// An AU can hold the previous carrier point metadata without repeating it.
    fn retains_carrier_points(&self, frame: &DecodedPayloadFrame) -> bool {
        self.pending_frames.back().is_some_and(|previous| {
            previous.object_binding == Some(ObjectRowBinding::CarrierPoints)
                && previous.frame.joc.header.downmix_index == frame.joc.header.downmix_index
                && previous.frame.programme_layout == frame.programme_layout
                && !frame
                    .oamd
                    .elements
                    .iter()
                    .any(|entry| matches!(entry.element, openjoc_oamd::OamdElement::Objects(_)))
        })
    }

    /// Renders one causal Flat7 access unit without the reconstruction
    /// timeline: the presentation owns its carrier and LFE delays, so the AU
    /// leaves the renderer exactly as long as it arrived.
    fn render_flat7_point_block(
        &mut self,
        frame: &DecodedPayloadFrame,
        base: &DecodedAccessUnitPcm,
        event: &openjoc_render::Flat7PointEvent,
    ) -> Result<RenderedBlock, OpenJocError> {
        let plan = flat7_speaker::point_layout(&self.layout).ok_or_else(|| {
            OpenJocError::Render(
                "the Flat7 point presentation does not own this speaker layout".to_owned(),
            )
        })?;
        let calibrated_base = base.with_dialnorm_applied();
        let lfe = calibrated_base.lfe.as_deref().ok_or_else(|| {
            OpenJocError::Render(
                "the Flat7 point presentation requires an internal base LFE plane".to_owned(),
            )
        })?;
        // The scratch planes are reused across access units; the rows are
        // copied and calibrated in place instead of cloned per frame.
        let mut rows = core::mem::take(&mut self.flat7_row_scratch);
        load_plane(&mut rows, &frame.decoded.reconstruction_basis.rows, base);
        // The quadrature plane carries the same object signal, so it needs the
        // same calibration; leaving it uncalibrated tilts the surround level.
        let mut quadrature_rows = core::mem::take(&mut self.flat7_quadrature_scratch);
        load_plane(
            &mut quadrature_rows,
            &frame.decoded.quadrature_basis.rows,
            base,
        );
        let latency = self.timeline.active_qmf_latency_samples();
        let state = self.flat7_point.get_or_insert_with(|| {
            flat7_speaker::Flat7Speaker::new(
                plan.rows,
                latency,
                self.panning_policy == SpeakerPanning::Phase,
            )
        });
        // The base plane of this presentation is the carrier input, not a bed
        // to re-add: the reconstruction rows already carry the whole object
        // presentation, and summing the carriers back in double-counts it.
        // A 2.0 target sums the base stereo downmix with the objects, so the
        // bed arrives as two already downmixed planes.
        let stereo = if plan.rows == openjoc_render::Flat7PointRows::FrontOnly {
            let matrix = openjoc_eac3::stereo_downmix_matrix(
                openjoc_eac3::StereoDownmixMode::Auto,
                base.downmix,
                &base.channel_locations,
            )
            .map_err(|error| OpenJocError::Render(error.to_string()))?;
            let samples = lfe.len();
            let mut left = vec![0.0_f64; samples];
            let mut right = vec![0.0_f64; samples];
            for (row, channel) in matrix.rows().iter().zip(&calibrated_base.channels) {
                for index in 0..samples {
                    left[index] += row.left() * channel[index];
                    right[index] += row.right() * channel[index];
                }
            }
            // A 2.0 presentation has no LFE channel, so the metadata-selected
            // LFE coefficient folds it into both planes instead of dropping it.
            if let (Some(coefficient), Some(lfe_plane)) =
                (matrix.lfe_coefficient(), calibrated_base.lfe.as_deref())
            {
                for index in 0..samples.min(lfe_plane.len()) {
                    let value = coefficient * lfe_plane[index];
                    left[index] += value;
                    right[index] += value;
                }
            }
            Some((
                vec![left, right],
                vec![
                    openjoc_eac3::ChannelLocation::Left,
                    openjoc_eac3::ChannelLocation::Right,
                ],
            ))
        } else {
            None
        };
        let (bed_source, bed_locations): (&[Vec<f64>], &[openjoc_eac3::ChannelLocation]) =
            match &stereo {
                Some((planes, locations)) => (planes, locations),
                None => (&[], &[]),
            };
        #[cfg(not(target_arch = "wasm32"))]
        let spatial_start = super::decode_timing::start(self.render_timing.enabled);
        let rendered = state.render(
            &rows,
            &quadrature_rows,
            lfe,
            bed_source,
            bed_locations,
            event,
        );
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(elapsed) = super::decode_timing::finish(spatial_start) {
            self.render_timing.spatial_bridge_render += elapsed;
        }
        // Return the buffers even when the render fails, so a bad frame does
        // not cost the next one an allocation.
        self.flat7_row_scratch = rows;
        self.flat7_quadrature_scratch = quadrature_rows;
        let rendered = rendered?;
        let empty = vec![0.0; lfe.len()];
        let channels = plan
            .order
            .into_iter()
            .map(|source| source.map_or_else(|| empty.clone(), |index| rendered[index].clone()))
            .collect();
        Ok(RenderedBlock {
            sample_rate: frame.sample_rate,
            logical_start_sample: frame.sample_range.start_sample,
            sample_count: lfe.len(),
            channels,
        })
    }

    fn render_aligned_outputs(
        &mut self,
        aligned: Vec<openjoc_joc::AlignedReconstructionOutput>,
    ) -> Result<Vec<RenderedBlock>, OpenJocError> {
        let mut rendered = Vec::new();
        for aligned_frame in aligned {
            let pending = self.pending_frames.pop_front().ok_or_else(|| {
                OpenJocError::Render("reconstruction timeline queue underflow".to_owned())
            })?;
            let aligned_base = DecodedAccessUnitPcm {
                sample_rate: aligned_frame.timeline.sample_rate,
                samples: u16::try_from(
                    aligned_frame.base_full_band_pcm.first().map_or(0, Vec::len),
                )
                .unwrap_or(u16::MAX),
                channel_locations: pending.channel_locations,
                channels: aligned_frame.base_full_band_pcm,
                lfe_location: pending.lfe_location,
                lfe: aligned_frame.lfe_pcm,
                downmix: pending.downmix,
                dialnorm: pending.dialnorm,
                dialnorm_segments: pending.dialnorm_segments,
            };
            let mut aligned_payload = pending.frame;
            aligned_payload.decoded.reconstruction_basis = aligned_frame.reconstruction_basis;
            rendered.push(self.render_aligned_block(
                &aligned_payload,
                &aligned_base,
                pending.compatibility_pcm.as_ref(),
                aligned_frame.timeline.logical_start_sample,
                pending.object_binding.is_some(),
                pending.dependent_channels_only,
            )?);
            // Reset only spatial history, at the aligned AU boundary. In
            // particular, do not inherit unbound positions on re-admission.
            if self
                .pending_frames
                .front()
                .is_some_and(|next| next.dependent_channels_only != pending.dependent_channels_only)
            {
                self.assembler.finish_epoch()?;
                self.assembler.reset();
                self.bridge.reset();
            }
        }
        Ok(rendered)
    }

    fn render_aligned_block(
        &mut self,
        frame: &DecodedPayloadFrame,
        base: &DecodedAccessUnitPcm,
        compatibility_pcm: Option<&DecodedAccessUnitPcm>,
        logical_start_sample: u64,
        object_rows_bound: bool,
        dependent_channels_only: bool,
    ) -> Result<RenderedBlock, OpenJocError> {
        if frame.sample_range.start_sample != self.expected_sample {
            return Err(OpenJocError::Render(format!(
                "expected sample {}, received {}",
                self.expected_sample, frame.sample_range.start_sample
            )));
        }
        let base_coordinates = self
            .base_coordinates
            .as_ref()
            .ok_or_else(|| OpenJocError::Render("missing Base coordinate topology".to_owned()))?;
        if base.sample_rate != frame.sample_rate {
            return Err(OpenJocError::FormatChanged {
                expected: frame.sample_rate,
                actual: base.sample_rate,
            });
        }
        let stereo = self.layout.is_stereo();
        let common_profile_stereo = self.uses_compatibility_stereo(frame);
        let calibrated_base = base.with_dialnorm_applied();
        if frame.is_null_spliced_standard_bed() {
            let samples = usize::try_from(frame.sample_range.len())
                .map_err(|_| OpenJocError::Render("sample count overflow".to_owned()))?;
            let mut active = vec![vec![0.0; samples]; self.layout.spatial().active_channel_count()];
            // The label order is immaterial for identically zero essences.
            // This is not a Base downmix: §6.3.2.2 bypasses only the LFE.
            if stereo {
                self.fold_independent_lfe(&mut active, &calibrated_base, 0)?;
            }
            return self.finish_aligned_speaker_block(
                frame,
                &calibrated_base,
                &active,
                samples,
                logical_start_sample,
                false,
            );
        }
        let mut calibrated_frame = frame.clone();
        if dependent_channels_only {
            // The fallback projects decoded channels, not unbound object events.
            calibrated_frame.oamd.elements.retain(|element| {
                !matches!(&element.element, openjoc_oamd::OamdElement::Objects(_))
            });
        }
        for row in &mut calibrated_frame.decoded.reconstruction_basis.rows {
            base.apply_dialnorm_to_samples(row);
        }
        let coordinate_count = base_coordinates
            .len()
            .checked_add(frame.decoded.reconstruction_basis.rows.len())
            .ok_or_else(|| OpenJocError::Render("coordinate count overflow".to_owned()))?;
        if let Some(expected) = self.expected_coordinates {
            if expected != coordinate_count {
                return Err(OpenJocError::Render(format!(
                    "coordinate count changed from {expected} to {coordinate_count}"
                )));
            }
        } else {
            self.expected_coordinates = Some(coordinate_count);
        }
        let bridge_frame = self.frame_bridge.frame(
            &calibrated_frame,
            base_coordinates,
            &calibrated_base.channels,
            calibrated_base.lfe.as_deref(),
        )?;
        let sample_count = usize::try_from(bridge_frame.sample_range.len())
            .map_err(|_| OpenJocError::Render("sample count overflow".to_owned()))?;
        let mut active =
            vec![vec![0.0; sample_count]; self.layout.spatial().active_channel_count()];
        #[cfg(not(target_arch = "wasm32"))]
        let assembly_start = super::decode_timing::start(self.render_timing.enabled);
        let (control, first_object_quantum) = match self.panning_policy {
            SpeakerPanning::Automatic => self
                .assembler
                .assemble_automatic_speaker_frame_with_reference_screen(
                    &calibrated_frame,
                    base_coordinates,
                    object_rows_bound,
                    self.reference_screen,
                )?,
            policy => (
                self.assembler.assemble_frame(
                    &calibrated_frame,
                    base_coordinates,
                    self.reference_screen,
                )?,
                (policy == SpeakerPanning::Objects).then_some(0),
            ),
        };
        let object_start = first_object_quantum
            .and_then(|quantum| usize::try_from(quantum.saturating_mul(32)).ok())
            .unwrap_or(sample_count);
        let calibrated_compatibility = if common_profile_stereo && object_start > 0 {
            Some(
                compatibility_pcm
                    .ok_or_else(|| {
                        OpenJocError::Render(
                            "missing admitted I0 compatibility PCM plane".to_owned(),
                        )
                    })?
                    .with_dialnorm_applied(),
            )
        } else {
            None
        };
        let compatibility_source = calibrated_compatibility
            .as_ref()
            .unwrap_or(&calibrated_base);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(elapsed) = super::decode_timing::finish(assembly_start) {
            self.render_timing.bridge_control_assembly = self
                .render_timing
                .bridge_control_assembly
                .saturating_add(elapsed);
        }
        #[cfg(not(target_arch = "wasm32"))]
        let spatial_start = super::decode_timing::start(self.render_timing.enabled);
        let mut boundaries = vec![0_usize, object_start, sample_count];
        for event in &control.events {
            let start = usize::try_from(event.quantum.saturating_mul(32)).unwrap_or(usize::MAX);
            if start < sample_count {
                boundaries.push(start);
            }
        }
        boundaries.sort_unstable();
        boundaries.dedup();
        let zero = vec![0.0; sample_count];
        for window in boundaries.windows(2) {
            let start = window[0];
            let end = window[1];
            let objects = start >= object_start;
            let event = control.events.iter().find(|event| {
                usize::try_from(event.quantum.saturating_mul(32)).ok() == Some(start)
            });
            let updates = event.map(|event| event.updates.as_slice());
            // This fallback has only implicit Base channels. An unbound
            // object ramp must not fade those channels in from silence.
            let ramp_duration = if dependent_channels_only {
                0
            } else {
                event.map_or(0, |event| u64::from(event.ramp_duration))
            };
            let silence = &zero[start..end];
            let base_planes = bridge_frame.basis.base_full_band_pcm.iter().map(|plane| {
                if stereo || objects {
                    silence
                } else {
                    &plane[start..end]
                }
            });
            let rows = bridge_frame
                .basis
                .reconstruction_basis
                .rows
                .iter()
                .map(|row| {
                    if dependent_channels_only || (common_profile_stereo && !objects) {
                        silence
                    } else {
                        &row[start..end]
                    }
                });
            let sliced = base_planes.chain(rows).collect::<Vec<_>>();
            let mut outputs = active
                .iter_mut()
                .map(|channel| &mut channel[start..end])
                .collect::<Vec<_>>();
            let topology = (start == 0)
                .then_some(control.initial_topology.as_ref())
                .flatten();
            self.bridge.render_coordinates(
                &sliced,
                topology,
                updates,
                self.layout.spatial(),
                ramp_duration,
                frame.sample_rate,
                &mut outputs,
            )?;
            if stereo && end == object_start {
                // The downmixer accepts a whole AU. Later object windows
                // overwrite their output slices with freshly rendered rows.
                add_stereo_base_downmix(&mut active, compatibility_source, self.downmix_policy)?;
            }
        }
        if stereo && object_start < sample_count {
            // The decoded rows already carry the full-band programme. RcLfe is
            // the separate PCM plane, with its own metadata-selected fold.
            self.fold_independent_lfe(&mut active, &calibrated_base, object_start)?;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(elapsed) = super::decode_timing::finish(spatial_start) {
            self.render_timing.spatial_bridge_render = self
                .render_timing
                .spatial_bridge_render
                .saturating_add(elapsed);
        }
        self.finish_aligned_speaker_block(
            frame,
            &calibrated_base,
            &active,
            sample_count,
            logical_start_sample,
            object_start < sample_count,
        )
    }

    fn fold_independent_lfe(
        &self,
        active: &mut [Vec<f64>],
        base: &DecodedAccessUnitPcm,
        start: usize,
    ) -> Result<(), OpenJocError> {
        let matrix = openjoc_eac3::stereo_downmix_matrix(
            super::stereo_downmix_mode(self.downmix_policy),
            base.downmix,
            &base.channel_locations,
        )
        .map_err(|error| OpenJocError::Render(error.to_string()))?;
        if let (Some(gain), Some(lfe)) = (matrix.lfe_coefficient(), base.lfe.as_deref()) {
            for channel in active {
                for (sample, lfe_sample) in channel[start..].iter_mut().zip(&lfe[start..]) {
                    *sample += gain * lfe_sample;
                }
            }
        }
        Ok(())
    }

    fn finish_aligned_speaker_block(
        &mut self,
        frame: &DecodedPayloadFrame,
        calibrated_base: &DecodedAccessUnitPcm,
        active: &[Vec<f64>],
        sample_count: usize,
        logical_start_sample: u64,
        rendered_objects: bool,
    ) -> Result<RenderedBlock, OpenJocError> {
        let mut channels = vec![vec![0.0; sample_count]; self.layout.channel_count()];
        let mut active_index = 0;
        for (output_index, channel) in self.layout.spatial().channels().iter().enumerate() {
            if channel.lfe {
                if let Some(lfe) = calibrated_base.lfe.as_deref() {
                    channels[output_index].copy_from_slice(lfe);
                }
            } else {
                channels[output_index].copy_from_slice(&active[active_index]);
                active_index += 1;
            }
        }
        self.apply_final_linked_gain(
            frame.sample_rate,
            &mut channels,
            calibrated_base.lfe.as_deref(),
        )?;
        self.render_decoded_objects = rendered_objects;
        self.expected_frame = self.expected_frame.saturating_add(1);
        self.expected_sample = self.expected_sample.saturating_add(sample_count as u64);
        Ok(RenderedBlock {
            sample_rate: frame.sample_rate,
            logical_start_sample,
            sample_count,
            channels,
        })
    }

    fn apply_final_linked_gain(
        &mut self,
        sample_rate: u32,
        channels: &mut [Vec<f64>],
        lfe: Option<&[f64]>,
    ) -> Result<(), OpenJocError> {
        if !self.linked_gain_enabled {
            return Ok(());
        }
        let sample_count = channels.first().map_or(0, Vec::len);
        // The public E-AC-3 adapter supplies 1536-sample frames, which are
        // split into the admitted 32-sample linked-gain blocks. Synthetic
        // short-frame renderer fixtures remain outside that adapter boundary.
        if sample_count != 1536
            && sample_count != FINAL_LINKED_GAIN_BLOCK_SAMPLES
            && sample_count != 40
        {
            return Ok(());
        }
        let active_lfe = lfe.is_some_and(|samples| !samples.is_empty());
        let active_channels = self
            .layout
            .spatial()
            .channels()
            .iter()
            .map(|channel| if channel.lfe { active_lfe } else { true })
            .collect::<Vec<_>>();
        let linked_gain = if let Some(linked_gain) = self.final_linked_gain.as_mut() {
            linked_gain
                .reconfigure(
                    sample_rate,
                    FINAL_LINKED_GAIN_BLOCK_SAMPLES,
                    &active_channels,
                )
                .map_err(|error: FinalLinkedGainError| OpenJocError::Render(error.to_string()))?;
            linked_gain
        } else {
            self.final_linked_gain = Some(
                FinalLinkedGain::new(
                    sample_rate,
                    FINAL_LINKED_GAIN_BLOCK_SAMPLES,
                    &active_channels,
                )
                .map_err(|error: FinalLinkedGainError| OpenJocError::Render(error.to_string()))?,
            );
            self.final_linked_gain
                .as_mut()
                .expect("linked gain was just initialized")
        };
        linked_gain
            .process(channels)
            .map_err(|error| OpenJocError::Render(error.to_string()))
    }

    pub(super) fn finish_with_reconstruction_tail(
        &mut self,
        tail: &ReconstructionBasis,
    ) -> Result<Vec<RenderedBlock>, OpenJocError> {
        if self.flat7_point.is_some() {
            // The point presentation is fully causal: every programmed sample
            // has already been emitted, so neither the timeline nor the linked
            // gain holds a tail that belongs in the output.
            if !self.pending_frames.is_empty() {
                return Err(OpenJocError::Render(
                    "reconstruction timeline left pending frames".to_owned(),
                ));
            }
            return Ok(Vec::new());
        }
        let aligned = self.timeline.finish(tail)?;
        let mut rendered = self.render_aligned_outputs(aligned)?;
        self.assembler.finish_epoch()?;
        if !self.pending_frames.is_empty() {
            return Err(OpenJocError::Render(
                "reconstruction timeline left pending frames".to_owned(),
            ));
        }
        if self.linked_gain_enabled {
            if let Some(linked_gain) = self.final_linked_gain.as_mut() {
                let sample_rate = linked_gain.sample_rate();
                let channels = linked_gain
                    .drain()
                    .map_err(|error| OpenJocError::Render(error.to_string()))?;
                rendered.push(RenderedBlock {
                    sample_rate,
                    logical_start_sample: self.expected_sample,
                    sample_count: FINAL_LINKED_GAIN_BLOCK_SAMPLES,
                    channels,
                });
            }
        }
        Ok(rendered)
    }

    pub(super) fn reset(&mut self) {
        self.bridge.reset();
        self.assembler.reset();
        self.timeline.reset();
        self.pending_frames.clear();
        self.expected_coordinates = None;
        self.next_input_frame = 0;
        self.expected_frame = 0;
        self.expected_sample = 0;
        self.base_coordinates = None;
        if let Some(linked_gain) = self.final_linked_gain.as_mut() {
            linked_gain.reset();
        }
        self.flat7_point = None;
        self.render_decoded_objects = false;
    }
}
