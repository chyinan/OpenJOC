use openjoc_adm::{
    AdmError, AdmExportPlan, AdmPolicy, StreamingAdmWriter, build_export, validate_adm_bwf,
    write_adm_bwf,
};
use openjoc_joc::ReconstructionBasis;
use openjoc_scene::{
    BindingCodecProfile, DecodedJocBindingFacts, Extent3, MetadataUpdate, OamdBindingObjectClass,
    ObjectClass, ObjectScene, Position, Position3, SemanticBindingState, ZoneConstraint,
};
use std::{fs, path::PathBuf};

fn scene() -> ObjectScene {
    ObjectScene {
        sample_rate: 48_000,
        duration_samples: 4,
        objects: vec![openjoc_scene::MetadataObject {
            object_id: 0,
            class: ObjectClass::Dynamic,
        }],
        metadata_timeline: Vec::new(),
        trim_timeline: Vec::new(),
        reconstruction_basis: Some(ReconstructionBasis {
            rows: vec![vec![-1.0, -0.25, 0.25, 1.0]],
        }),
        base_lfe_pcm: Some(vec![0.0, 0.1, -0.1, 0.0]),
        semantic_binding: SemanticBindingState::Unresolved,
    }
}

#[test]
fn best_effort_export_is_deterministic_and_structurally_valid() {
    let first = build_export(&scene(), AdmPolicy::BestEffort).expect("build export");
    let second = build_export(&scene(), AdmPolicy::BestEffort).expect("build export");
    assert_eq!(first.xml, second.xml);
    assert_eq!(
        first.report.generated_signal_identities,
        second.report.generated_signal_identities
    );
    assert_eq!(first.report.dynamic_objects_with_bound_pcm, 0);
    assert_eq!(first.report.reconstructed_signal_count, 1);
    assert_eq!(first.report.bed_direct_speaker_count, 6);
    assert_eq!(first.report.generated_silent_bed_placeholder_count, 5);
    assert!(first.xml.contains("OpenJOC Reconstructed Signal 01"));
    assert!(first.xml.contains("<speakerLabel>RC_LFE</speakerLabel>"));
    assert!(
        first
            .xml
            .contains("xmlns=\"urn:ebu:metadata-schema:ebuCore_2016\"")
    );
    assert!(first.xml.contains("audioProgrammeID=\"APR_1001\""));
    assert!(
        first
            .xml
            .contains("audioBlockFormatID=\"AB_00031007_00000001\"")
    );
    assert!(
        first
            .xml
            .contains("<audioTrackFormatIDRef>AT_00031007_01</audioTrackFormatIDRef>")
    );
    assert!(!first.xml.contains("trackIndex="));

    let path = temp_path("best-effort");
    write_adm_bwf(&path, &scene(), AdmPolicy::BestEffort).expect("write ADM BWF");
    let summary = validate_adm_bwf(&path).expect("validate ADM BWF");
    assert_eq!(summary.container, "RIFF");
    assert_eq!(
        summary.chunks,
        ["JUNK", "fmt ", "data", "axml", "chna", "dbmd"]
    );
    assert_eq!(summary.channels, 7);
    assert_eq!(summary.chna_tracks, 7);
    assert_eq!(summary.data_bytes, 84);
    fs::remove_file(path).expect("remove test artifact");
}

#[test]
fn strict_export_rejects_unresolved_binding() {
    assert!(matches!(
        build_export(&scene(), AdmPolicy::Strict),
        Err(AdmError::StrictUnresolvedBinding)
    ));
}

fn admitted_scene() -> ObjectScene {
    let duration_samples = 4_usize;
    let mut objects = vec![openjoc_scene::MetadataObject {
        object_id: 0,
        class: ObjectClass::Lfe,
    }];
    objects.extend((1..=15).map(|object_id| openjoc_scene::MetadataObject {
        object_id,
        class: ObjectClass::Dynamic,
    }));
    let mut metadata_timeline = Vec::new();
    for object_id in 1..=15 {
        for (start_sample, x) in [(0, 0.0), (2, 1.0)] {
            metadata_timeline.push(MetadataUpdate {
                object_id,
                start_sample,
                ramp_duration: 0,
                active: true,
                position: Position::Room(Position3 { x, y: 0.25, z: 0.0 }),
                size: Extent3 {
                    width: 0.0,
                    depth: 0.0,
                    height: 0.0,
                },
                priority: 0.0,
                gain_db: None,
                channel_lock: false,
                zones: [ZoneConstraint::Include; 6],
                divergence: 0.0,
                trim_disabled: false,
            });
        }
    }
    ObjectScene {
        sample_rate: 48_000,
        duration_samples: 4,
        objects,
        metadata_timeline,
        trim_timeline: Vec::new(),
        reconstruction_basis: Some(ReconstructionBasis {
            rows: (0..15).map(|_| vec![0.125; duration_samples]).collect(),
        }),
        base_lfe_pcm: Some(vec![0.0; duration_samples]),
        semantic_binding: SemanticBindingState::ResolvedWithinCarrier,
    }
}

#[test]
fn admitted_binding_exports_dynamic_position_blocks_and_preserves_base_lfe() {
    let first = build_export(&admitted_scene(), AdmPolicy::BestEffort).expect("build bound export");
    let second =
        build_export(&admitted_scene(), AdmPolicy::BestEffort).expect("build bound export");
    assert_eq!(first.xml, second.xml);
    assert_eq!(first.report.dynamic_objects_with_bound_pcm, 15);
    assert_eq!(first.report.decoded_joc_objects_bound, 15);
    assert_eq!(first.report.decoded_joc_objects_unbound, 0);
    assert!(first.report.dynamic_metadata_exported);
    assert_eq!(
        first.report.decoded_joc_binding_profile,
        Some("E_AC_3_JOC_OBSERVED_ORDINARY_PROFILE")
    );
    assert!(!first.report.original_authored_identity_recovered);
    assert!(
        first
            .report
            .generated_signal_identities
            .iter()
            .any(|name| name == "OpenJOC Reconstructed JOC Object 01")
    );
    assert!(
        first
            .xml
            .contains("<position coordinate=\"X\">-1.000000</position>")
    );
    assert!(
        first
            .xml
            .contains("<position coordinate=\"X\">1.000000</position>")
    );
    assert!(
        first
            .xml
            .contains("<position coordinate=\"Y\">0.500000</position>")
    );
    assert!(first.xml.contains("_00000002\" rtime="));
    assert!(
        first
            .xml
            .contains("<jumpPosition interpolationLength=\"0\">1</jumpPosition>")
    );
    assert!(
        first
            .xml
            .contains("<jumpPosition interpolationLength=\"0.005208\">1</jumpPosition>")
    );
    assert!(first.xml.contains("<speakerLabel>RC_LFE</speakerLabel>"));

    let path = temp_path("bound-dynamic");
    write_adm_bwf(&path, &admitted_scene(), AdmPolicy::Strict).expect("write bound ADM BWF");
    let summary = validate_adm_bwf(&path).expect("validate bound ADM BWF");
    assert_eq!(summary.channels, 21);
    fs::remove_file(path).expect("remove test artifact");
}

#[test]
fn dynamic_block_times_use_contiguous_adm_timecodes() {
    for (rate, middle, last, end) in [
        (
            48_000,
            "00:00:00.000041667",
            "00:00:00.000041666",
            "00:00:00.000083333",
        ),
        (
            96_000,
            "00:00:00.000020833",
            "00:00:00.000020834",
            "00:00:00.000041667",
        ),
    ] {
        let mut scene = admitted_scene();
        scene.sample_rate = rate;
        let export = build_export(&scene, AdmPolicy::Strict).expect("build dynamic export");
        let doc = roxmltree::Document::parse(&export.xml).expect("ADM XML");
        let objects: Vec<_> = doc
            .descendants()
            .filter(|node| {
                node.has_tag_name("audioBlockFormat") && node.attribute("rtime").is_some()
            })
            .collect();
        assert_eq!(objects.len(), 30);
        for pair in objects.chunks_exact(2) {
            assert_eq!(pair[0].attribute("rtime"), Some("00:00:00.000000000"));
            assert_eq!(pair[0].attribute("duration"), Some(middle));
            assert_eq!(pair[1].attribute("rtime"), Some(middle));
            assert_eq!(pair[1].attribute("duration"), Some(last));
        }
        let programme = doc
            .descendants()
            .find(|n| n.has_tag_name("audioProgramme"))
            .unwrap();
        assert_eq!(programme.attribute("end"), Some(end));
    }
}

#[test]
fn dynamic_jump_interpolation_uses_seconds_at_96_khz() {
    let mut source = admitted_scene();
    source.sample_rate = 96_000;
    let export = build_export(&source, AdmPolicy::Strict).expect("build 96 kHz ADM");
    assert_eq!(export.xml.matches("interpolationLength=\"0\"").count(), 15);
    assert_eq!(
        export
            .xml
            .matches("interpolationLength=\"0.002604\"")
            .count(),
        15
    );

    let path = temp_path("bound-dynamic-96khz");
    write_adm_bwf(&path, &source, AdmPolicy::Strict).expect("write 96 kHz ADM BWF");
    let summary = validate_adm_bwf(&path).expect("validate 96 kHz ADM BWF");
    assert_eq!(summary.sample_rate, 96_000);
    assert_eq!(summary.data_bytes, 252);
    fs::remove_file(path).expect("remove test artifact");
}

#[test]
fn scoped_warp3_compat_profile_exports_decoded_object_metadata_under_strict_policy() {
    let mut classes = vec![OamdBindingObjectClass::BaseLfe];
    classes.extend(std::iter::repeat_n(OamdBindingObjectClass::Dynamic, 15));
    let facts = DecodedJocBindingFacts::new(
        BindingCodecProfile::EAc3JocObservedOrdinaryCompatWarp3,
        15,
        15,
        classes,
    );
    let profile = openjoc_scene::admit_decoded_joc_binding(&facts).expect("scoped profile");
    let source = admitted_scene();
    let mut plan = AdmExportPlan::new(
        source.sample_rate,
        source.duration_samples,
        15,
        true,
        15,
        16,
        SemanticBindingState::ResolvedWithinCarrier,
        AdmPolicy::Strict,
    )
    .expect("plan");

    plan.apply_decoded_joc_binding_metadata(&source.metadata_timeline, &profile)
        .expect("raw3-compatible decoded scene is admitted within scope");
}

#[test]
fn unsupported_dynamic_transition_fails_closed_by_policy() {
    let mut scene = admitted_scene();
    scene.metadata_timeline[0].active = false;
    let best_effort = build_export(&scene, AdmPolicy::BestEffort).expect("best effort fallback");
    assert!(!best_effort.report.dynamic_metadata_exported);
    assert_eq!(best_effort.report.decoded_joc_objects_bound, 0);
    assert!(best_effort.report.unsupported_binding_reason.is_some());
    assert!(best_effort.xml.contains("OpenJOC Reconstructed Signal 01"));
    assert!(matches!(
        build_export(&scene, AdmPolicy::Strict),
        Err(AdmError::UnsupportedDynamicMetadata(_))
    ));
}

#[test]
fn streaming_writer_handles_file_backed_multimegabyte_output() {
    let duration = 400_000_u64;
    let plan = AdmExportPlan::new(
        48_000,
        duration,
        2,
        true,
        2,
        3,
        SemanticBindingState::Unresolved,
        AdmPolicy::BestEffort,
    )
    .expect("plan");
    let path = temp_path("file-backed-streaming");
    let file = fs::File::create(&path).expect("create output");
    let mut writer = StreamingAdmWriter::new(file, plan).expect("writer");
    let mut remaining = duration;
    while remaining > 0 {
        let frames = usize::try_from(remaining.min(1536)).expect("bounded frames");
        writer
            .write_pcm(
                &[vec![0.125; frames], vec![-0.125; frames]],
                Some(&vec![0.0; frames]),
            )
            .expect("bounded chunk");
        remaining -= u64::try_from(frames).expect("bounded frames");
    }
    let (file, _, stats) = writer.finish().expect("finish");
    file.sync_all().expect("sync output");
    assert_eq!(stats.max_chunk_frames, 1536);
    assert!(fs::metadata(&path).expect("metadata").len() > 3_600_000);
    let summary = validate_adm_bwf(&path).expect("validate file-backed output");
    assert_eq!(summary.data_bytes, 9_600_000);
    assert_eq!(summary.channels, 8);
    fs::remove_file(path).expect("remove test artifact");
}

fn temp_path(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "openjoc-adm-test-{label}-{}-{}.wav",
        std::process::id(),
        std::thread::current().name().unwrap_or("thread")
    ))
}

/// Keep a new keyframe if the previous move has not settled, when a source
/// property changes, and when targets merely serialize to the same precision.
#[test]
fn dense_holds_compact_without_removing_changes_or_interrupted_ramps() {
    for rate in [48_000, 96_000] {
        let mut source = admitted_scene();
        source.sample_rate = rate;
        source.duration_samples = 4096;
        for row in &mut source.reconstruction_basis.as_mut().unwrap().rows {
            row.resize(4096, 0.125);
        }
        source.base_lfe_pcm.as_mut().unwrap().resize(4096, 0.0);
        source.metadata_timeline.retain(|u| u.start_sample == 0);
        let first = source.metadata_timeline[0].clone();
        for (t, x, gain) in [
            (450, 0.0, None),               // initial position is immediate; this is a hold
            (900, 1.0, None),               // real movement
            (1149, 1.0, None),              // 249 samples: retain interrupted movement
            (1399, 1.0, None),              // exactly 250 samples since last event: settled
            (1799, 1.0, Some(-3.0)),        // keep raw property change
            (2199, 1.0, Some(-3.0)),        // only a hold
            (2599, 0.0, Some(-3.0)),        // return to initial position
            (2999, 0.00000001, Some(-3.0)), // same XML precision, different target
            (3399, 0.00000001, Some(-3.0)),
        ] {
            let mut update = first.clone();
            update.start_sample = t;
            update.position = Position::Room(Position3 { x, y: 0.25, z: 0.0 });
            update.gain_db = gain;
            source.metadata_timeline.push(update);
        }
        let export = build_export(&source, AdmPolicy::Strict).unwrap();
        let doc = roxmltree::Document::parse(&export.xml).unwrap();
        let channels: Vec<_> = doc
            .descendants()
            .filter(|n| {
                n.has_tag_name("audioChannelFormat")
                    && n.attribute("typeDefinition") == Some("Objects")
            })
            .collect();
        assert_eq!(channels.len(), 15);
        let start = |s: u64| {
            format!(
                "00:00:00.{:09}",
                (s * 1_000_000_000 + u64::from(rate) / 2) / u64::from(rate)
            )
        };
        let retained: Vec<_> = channels[0]
            .children()
            .filter(|n| n.has_tag_name("audioBlockFormat"))
            .map(|n| n.attribute("rtime").unwrap())
            .collect();
        assert_eq!(retained, [0, 900, 1149, 1799, 2599, 2999].map(start));
        assert!(channels[1..].iter().all(|channel| {
            channel
                .children()
                .filter(|n| n.has_tag_name("audioBlockFormat"))
                .count()
                == 1
        }));
        // Even a repeated target must not hide the invalid timing/position.
        let last = source.metadata_timeline.last().unwrap().clone();
        source.metadata_timeline.push(last);
        assert!(build_export(&source, AdmPolicy::Strict).is_err());
        let last = source.metadata_timeline.last_mut().unwrap();
        last.start_sample += 1;
        last.position = Position::Room(Position3 {
            x: f64::NAN,
            y: 0.25,
            z: 0.0,
        });
        assert!(build_export(&source, AdmPolicy::Strict).is_err());
    }
}
