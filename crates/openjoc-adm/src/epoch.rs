//! Source-epoch planning for reconstructed ADM export. Track identities are
//! allocated per explicitly delimited decoder epoch, never by equal row count.
use super::{
    AdmDynamicBlock, AdmError, AdmExportPlan, AdmPolicy, DecodedJocBindingProfile, MappingStatus,
    MetadataUpdate, SemanticBindingState, Serialize, TrackDescriptor, TrackKind,
    generated_object_ids, make_xml, mapping_table, position_for_adm,
};
use std::ops::Range;

/// A validated source interval, with local decoded-object slots and their
/// metadata. The caller must prove a null reconstruction using the actual
/// decoded basis and its complete aligned tail, and recheck it at PCM write.
#[derive(Clone, Debug, PartialEq)]
pub struct AdmSourceEpoch {
    pub start_sample: u64,
    pub end_sample: u64,
    pub first_access_unit: u64,
    pub access_units: u64,
    pub reconstruction_signal_count: usize,
    pub dynamic_object_count: usize,
    pub metadata_object_count: usize,
    pub binding_profile: Option<DecodedJocBindingProfile>,
    pub binding_reason: Option<String>,
    pub metadata_timeline: Vec<MetadataUpdate>,
    /// No non-LFE reconstruction essence exists in the entire source epoch.
    pub proven_null_reconstruction: bool,
}

/// Transfer of a local source epoch into one fixed set of ADM transport rows.
/// A null epoch has an empty row range and requires all its incoming rows to
/// remain precisely zero; the separately retained Base LFE is never omitted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdmEpochTransport {
    pub rows: Range<usize>,
    pub source_row_count: usize,
    pub proven_null_reconstruction: bool,
}

/// Explicit source identity and validity scope in the CLI sidecar. These
/// indices identify transport rows, not authored objects or speaker labels.
#[derive(Clone, Debug, Serialize)]
pub struct AdmSourceEpochReport {
    pub start_sample: u64,
    pub end_sample: u64,
    pub first_access_unit: u64,
    pub access_units: u64,
    pub source_reconstruction_rows: usize,
    pub source_dynamic_objects: usize,
    pub source_metadata_objects: usize,
    pub first_transport_row: usize,
    pub transport_row_count: usize,
    pub binding_state: &'static str,
    pub binding_profile: Option<&'static str>,
    pub binding_reason: Option<String>,
}

// Do not use rounded XML coordinates as an equality key. Be conservative even
// about source properties not currently emitted by the reconstructed profile:
// if an anchor, extent, gain, etc. changes, keep its original event boundary.
fn same_hold_state(left: &MetadataUpdate, right: &MetadataUpdate) -> bool {
    use openjoc_scene::{Position, Position3};
    let coords = |p: &Position3| [p.x, p.y, p.z].map(f64::to_bits);
    let state = |u: &MetadataUpdate| {
        // Destructure exhaustively so a newly supported property cannot be
        // silently omitted from this decision.
        let MetadataUpdate {
            object_id,
            start_sample: _,
            ramp_duration,
            active,
            position,
            size,
            priority,
            gain_db,
            channel_lock,
            zones,
            divergence,
            trim_disabled,
        } = u;
        let (anchor, room, coded) = match position {
            Position::Room(p) => (0, coords(p), None),
            Position::RoomAtInfinity {
                boundary_intersection,
            } => (1, coords(boundary_intersection), None),
            Position::Screen {
                coded,
                interpolated_room,
            } => (2, coords(interpolated_room), Some(coords(coded))),
            // position_for_adm rejects these before coalescing.
            Position::Speaker(_) | Position::IntermediateSpatial(_) => return None,
        };
        Some((
            *object_id,
            *ramp_duration,
            *active,
            (anchor, room, coded),
            [size.width, size.depth, size.height, *priority, *divergence].map(f64::to_bits),
            gain_db.map(f64::to_bits),
            *channel_lock,
            *zones,
            *trim_disabled,
        ))
    };
    state(left).is_some_and(|key| Some(key) == state(right))
}

pub(super) fn dynamic_blocks_for_epoch(
    metadata_timeline: &[MetadataUpdate],
    profile: &DecodedJocBindingProfile,
    epoch_start: u64,
    epoch_end: u64,
    duration: u64,
) -> Result<Vec<Vec<AdmDynamicBlock>>, AdmError> {
    let bound_objects = profile
        .bind_decoded_objects()
        .map_err(|error| AdmError::UnsupportedDynamicMetadata(error.to_string()))?;
    let mut dynamic_blocks = Vec::with_capacity(bound_objects.len());
    for bound in &bound_objects {
        let updates = metadata_timeline
            .iter()
            .filter(|update| {
                update.object_id == u32::try_from(bound.oamd_total_index.0).unwrap_or(u32::MAX)
            })
            .collect::<Vec<_>>();
        if updates.is_empty() {
            return Err(AdmError::UnsupportedDynamicMetadata(format!(
                "no OAMD metadata updates for admitted dynamic ordinal {}",
                bound.oamd_dynamic_ordinal.0
            )));
        }
        if updates.iter().any(|update| !update.active) {
            return Err(AdmError::UnsupportedDynamicMetadata(format!(
                "inactive transition is not admitted for dynamic ordinal {}",
                bound.oamd_dynamic_ordinal.0
            )));
        }
        let mut blocks: Vec<AdmDynamicBlock> = Vec::new();
        for (index, update) in updates.iter().enumerate() {
            let next_start = updates
                .get(index + 1)
                .map_or(epoch_end, |next| next.start_sample);
            if update.start_sample >= next_start || next_start > epoch_end {
                return Err(AdmError::UnsupportedDynamicMetadata(format!(
                    "non-contiguous OAMD timing for dynamic ordinal {}",
                    bound.oamd_dynamic_ordinal.0
                )));
            }
            let position = position_for_adm(&update.position)?;
            // Every event is still validated above. Only extend a hold if
            // the retained block's initial jump has already reached its
            // target. The first block is immediate; later moves take 250
            // samples. The original start (and thus the ramp) stays put.
            let immediate = blocks.len() == 1;
            if let Some(previous) = blocks.last_mut()
                && (immediate
                    || previous.duration_samples
                        >= u64::from(super::DOLBY_SUBSEQUENT_JUMP_INTERPOLATION_SAMPLES))
                && same_hold_state(updates[index - 1], update)
            {
                previous.duration_samples = next_start - previous.start_sample;
                continue;
            }
            blocks.push(AdmDynamicBlock {
                start_sample: update.start_sample,
                duration_samples: next_start - update.start_sample,
                position,
            });
        }
        if blocks[0].start_sample != epoch_start
            || blocks
                .last()
                .is_none_or(|block| block.start_sample + block.duration_samples != epoch_end)
        {
            return Err(AdmError::UnsupportedDynamicMetadata(format!(
                "dynamic ordinal {} does not cover the complete source epoch",
                bound.oamd_dynamic_ordinal.0
            )));
        }
        // The ADM master profile requires full-programme object lifetime.
        // Transport outside this source epoch contains only explicit zero
        // PCM. Holding the first/last position there is not a source
        // identity or a claim of activity in another epoch.
        blocks[0].duration_samples += epoch_start;
        blocks[0].start_sample = 0;
        let last = blocks.last_mut().expect("nonempty epoch metadata");
        last.duration_samples += duration - epoch_end;
        dynamic_blocks.push(blocks);
    }

    Ok(dynamic_blocks)
}

impl AdmExportPlan {
    /// Builds one fixed-track transport from independent source epochs. Every
    /// epoch gets distinct row identities; no identity is inferred from equal
    /// row counts, profiles or repeated OAMD slot numbers. The original single
    /// epoch metadata conversion and strict policy are retained.
    pub fn from_source_epochs(
        sample_rate: u32,
        duration_samples: u64,
        base_lfe_present: bool,
        epochs: &[AdmSourceEpoch],
        policy: AdmPolicy,
    ) -> Result<(Self, Vec<AdmEpochTransport>, Vec<AdmSourceEpochReport>), AdmError> {
        Self::plan_source_epochs(
            sample_rate,
            duration_samples,
            base_lfe_present,
            epochs,
            policy,
            true,
        )
    }
    pub(super) fn plan_source_epochs(
        sample_rate: u32,
        duration_samples: u64,
        base_lfe_present: bool,
        epochs: &[AdmSourceEpoch],
        policy: AdmPolicy,
        include_adm: bool,
    ) -> Result<(Self, Vec<AdmEpochTransport>, Vec<AdmSourceEpochReport>), AdmError> {
        let mut next_sample = 0;
        let mut next_au = 0;
        let mut total_rows = 0usize;
        let mut total_dynamic = 0usize;
        let mut total_metadata = 0usize;
        let mut bound_count = 0usize;
        let mut reports = Vec::with_capacity(epochs.len());
        let mut transports = Vec::with_capacity(epochs.len());
        let mut bound_blocks = Vec::new();
        for epoch in epochs {
            if epoch.start_sample != next_sample
                || epoch.end_sample <= epoch.start_sample
                || epoch.end_sample > duration_samples
                || epoch.first_access_unit != next_au
                || epoch.access_units == 0
                || epoch.reconstruction_signal_count == 0
                || epoch.dynamic_object_count > epoch.metadata_object_count
            {
                return Err(AdmError::InvalidScene(
                    "non-contiguous or invalid decoded ADM source epoch".to_owned(),
                ));
            }
            next_sample = epoch.end_sample;
            next_au = next_au
                .checked_add(epoch.access_units)
                .ok_or(AdmError::SizeOverflow)?;
            total_dynamic = total_dynamic
                .checked_add(epoch.dynamic_object_count)
                .ok_or(AdmError::SizeOverflow)?;
            total_metadata = total_metadata
                .checked_add(epoch.metadata_object_count)
                .ok_or(AdmError::SizeOverflow)?;
            let first_row = total_rows;
            let (state, profile_name, reason) = if epoch.proven_null_reconstruction {
                if !base_lfe_present
                    || epoch.dynamic_object_count != 0
                    || epoch.binding_profile.is_some()
                {
                    return Err(AdmError::InvalidScene("null ADM source epoch does not meet the decoded Base-LFE/zero-object proof".to_owned()));
                }
                // This proves absence of non-LFE essence, not a spatial
                // binding for the bed metadata. Strict keeps rejecting it.
                if policy == AdmPolicy::Strict {
                    return Err(AdmError::StrictUnresolvedBinding);
                }
                ("proven_null_reconstruction", None, Some("decoded non-LFE reconstruction and owned tail are exactly zero; no identity inferred for source bed rows".to_owned()))
            } else {
                total_rows = total_rows
                    .checked_add(epoch.reconstruction_signal_count)
                    .ok_or(AdmError::SizeOverflow)?;
                if total_rows > 118 {
                    return Err(AdmError::InvalidScene("independent source epochs exceed the Dolby Atmos ADM limit of 118 object signals; export shorter source intervals".to_owned()));
                }
                let admitted = epoch.binding_profile.as_ref().filter(|p| {
                    p.joc_object_count() == epoch.reconstruction_signal_count
                        && p.joc_object_count() == epoch.dynamic_object_count
                });
                if include_adm {
                    let result =
                        admitted
                            .ok_or(AdmError::StrictUnresolvedBinding)
                            .and_then(|profile| {
                                dynamic_blocks_for_epoch(
                                    &epoch.metadata_timeline,
                                    profile,
                                    epoch.start_sample,
                                    epoch.end_sample,
                                    duration_samples,
                                )
                                .map(|blocks| (profile.profile_name(), blocks))
                            });
                    match result {
                        Ok((name, blocks)) => {
                            bound_count += blocks.len();
                            bound_blocks.extend(
                                blocks
                                    .into_iter()
                                    .enumerate()
                                    .map(|(i, b)| (first_row + i, b)),
                            );
                            ("resolved_within_epoch", Some(name), None)
                        }
                        Err(error) => {
                            if policy == AdmPolicy::Strict {
                                return Err(error);
                            }
                            (
                                "unresolved",
                                None,
                                Some(
                                    epoch
                                        .binding_reason
                                        .clone()
                                        .unwrap_or_else(|| error.to_string()),
                                ),
                            )
                        }
                    }
                } else if let Some(profile) = admitted {
                    // The decoder admitted the row/slot relation, not an ADM trajectory.
                    ("carrier_local_rows", Some(profile.profile_name()), None)
                } else {
                    ("unresolved", None, epoch.binding_reason.clone())
                }
            };
            reports.push(AdmSourceEpochReport {
                start_sample: epoch.start_sample,
                end_sample: epoch.end_sample,
                first_access_unit: epoch.first_access_unit,
                access_units: epoch.access_units,
                source_reconstruction_rows: epoch.reconstruction_signal_count,
                source_dynamic_objects: epoch.dynamic_object_count,
                source_metadata_objects: epoch.metadata_object_count,
                first_transport_row: first_row,
                transport_row_count: total_rows - first_row,
                binding_state: state,
                binding_profile: profile_name,
                binding_reason: reason,
            });
            transports.push(AdmEpochTransport {
                rows: first_row..total_rows,
                source_row_count: epoch.reconstruction_signal_count,
                proven_null_reconstruction: epoch.proven_null_reconstruction,
            });
        }
        if next_sample != duration_samples {
            return Err(AdmError::InvalidScene(
                "ADM source epochs do not cover the complete programme".to_owned(),
            ));
        }
        let fully_bound = total_rows != 0
            && bound_count == total_rows
            && reports
                .iter()
                .all(|r| r.binding_state == "resolved_within_epoch");
        let mut plan = Self::new_for_output(
            sample_rate,
            duration_samples,
            total_rows,
            base_lfe_present,
            total_dynamic,
            total_metadata,
            if fully_bound {
                SemanticBindingState::ResolvedWithinCarrier
            } else {
                SemanticBindingState::Unresolved
            },
            policy,
            include_adm,
        )?;
        if !include_adm {
            return Ok((plan, transports, reports));
        }
        if epochs.len() == 1 {
            // Preserve the existing single-epoch report and exact XML.
            if fully_bound {
                plan.apply_bound_dynamic_blocks(
                    bound_blocks.into_iter().map(|(_, blocks)| blocks).collect(),
                    reports[0]
                        .binding_profile
                        .ok_or(AdmError::StrictUnresolvedBinding)?,
                )?;
            } else {
                plan.set_decoded_binding_unavailable(
                    reports[0]
                        .binding_reason
                        .clone()
                        .unwrap_or_else(|| "decoded JOC/OAMD binding is unavailable".to_owned()),
                )?;
            }
            return Ok((plan, transports, reports));
        }
        for (index, blocks) in bound_blocks {
            let track = plan
                .tracks
                .iter_mut()
                .find(|track| track.kind == TrackKind::Reconstruction(index))
                .ok_or_else(|| {
                    AdmError::InvalidScene(format!("missing planned reconstruction track {index}"))
                })?;
            track.bound_decoded_joc_object = true;
            track.dynamic_blocks = blocks;
        }
        // Never promote an epoch-scoped relationship to a single
        // programme-wide authored/object identity.
        plan.report.semantic_binding_state = "unresolved";
        plan.report.decoded_joc_object_binding_state = "epoch_scoped";
        plan.report.decoded_joc_binding_profile = None;
        plan.report.decoded_joc_objects_bound = bound_count;
        plan.report.dynamic_objects_with_bound_pcm = bound_count;
        plan.report.decoded_joc_objects_unbound = total_dynamic.saturating_sub(bound_count);
        plan.report.dynamic_metadata_exported = bound_count != 0;
        plan.report.unsupported_binding_reason = (!fully_bound).then(|| "source epochs contain unresolved or proven-null non-LFE reconstruction; see source_reconstruction_epochs".to_owned());
        plan.report.mapping = mapping_table().to_vec();
        for mapping in &mut plan.report.mapping {
            match mapping.semantic {
                "reconstruction_signal_identity" => {
                    mapping.detail = "Each ADM track is a local decoded row in a distinct source epoch, with explicit zero PCM outside that epoch; authored identity is not recovered.";
                }
                "audio_to_spatial_metadata_binding" => {
                    mapping.status = if fully_bound {
                        MappingStatus::Exact
                    } else if bound_count == 0 {
                        MappingStatus::Unresolved
                    } else {
                        MappingStatus::Approximated
                    };
                    mapping.detail = "Only individually admitted source epochs carry decoded-JOC/OAMD metadata bindings; see source_reconstruction_epochs. No association spans a source epoch boundary.";
                }
                "dynamic_object_position_and_trajectory" if bound_count != 0 => {
                    mapping.status = MappingStatus::Approximated;
                    mapping.detail = "Admitted epoch positions are retained on their source clock. First/last positions extend only into explicitly silent transport outside the epoch.";
                }
                _ => {}
            }
        }
        plan.report.approximations.push("separate source epochs use full-programme silent transport tracks outside their own source intervals");
        plan.report.warnings.push("Transport object lifetimes do not establish source identity or activity outside the indicated source epoch. Proven-null non-LFE reconstruction gets no object tracks; independent Base LFE is retained.".to_owned());
        plan.report.generated_signal_identities = plan
            .tracks
            .iter()
            .map(TrackDescriptor::signal_name)
            .collect();
        plan.report.generated_object_ids = generated_object_ids(&plan.tracks);
        plan.xml = make_xml(sample_rate, duration_samples, &plan.tracks);
        plan.refresh_serialized_layout()?;
        Ok((plan, transports, reports))
    }
}
