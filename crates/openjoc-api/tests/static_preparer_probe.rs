#[allow(dead_code)]
#[path = "support/sofa.rs"]
mod sofa_fixture;
#[cfg(feature = "embedded-builtin-hrtf")]
use openjoc_api::BuiltinHrtf;
use openjoc_api::{
    BinauralConfig, BinauralLfePolicy, OpenJocConfig, OpenJocPacket, OpenJocSession, OpenJocStatus,
    RenderMode, SofaLoadLimits, StaticBinauralPreparer,
};
const LIMIT: usize = 1024 * 1024;
const DATA: &[u8] = include_bytes!("fixtures/timestamps.ec3");
fn custom(bytes: Vec<u8>) -> OpenJocConfig {
    OpenJocConfig {
        render_mode: RenderMode::Binaural,
        speaker_layout: "5.1".into(),
        binaural: Some(BinauralConfig::from_sofa_bytes(
            bytes,
            "5.1",
            BinauralLfePolicy::EqualPowerDualMono,
        )),
        ..OpenJocConfig::default()
    }
}
#[derive(PartialEq, Debug)]
struct Output {
    pcm: Vec<u32>,
    frames: Vec<(Option<i64>, usize, u32, Vec<String>)>,
    fingerprint: String,
    latency: usize,
}
fn decode(s: &mut OpenJocSession, pts: i64) -> Output {
    let mut out = Output {
        pcm: Vec::new(),
        frames: Vec::new(),
        fingerprint: s.effective_config_fingerprint(),
        latency: s.latency_samples(),
    };
    let mut collect = |s: &mut OpenJocSession| {
        while let Some(x) = s.receive_frame() {
            out.frames.push((
                x.pts_samples,
                x.sample_count,
                x.sample_rate,
                x.channel_labels,
            ));
            out.pcm
                .extend(x.interleaved_f32.into_iter().map(f32::to_bits));
        }
    };
    for (i, b) in DATA.chunks_exact(4096).enumerate() {
        s.push_packet(OpenJocPacket {
            data: b,
            pts_samples: Some(pts + i64::try_from(i).unwrap() * 1536),
            discontinuity: false,
            preroll: false,
        })
        .unwrap();
        collect(s);
    }
    let mut ended = false;
    for _ in 0..12 {
        let st = s.drain().unwrap();
        collect(s);
        if st == OpenJocStatus::EndOfStream {
            ended = true;
            break;
        }
    }
    assert!(ended && out.pcm.iter().any(|x| x & 0x7fffffff != 0));
    out
}
fn with_prep(c: OpenJocConfig, p: &StaticBinauralPreparer) -> OpenJocSession {
    OpenJocSession::new_with_static_binaural_preparer(c, p.clone(), SofaLoadLimits::default())
        .unwrap()
}
#[test]
fn same_prepared_hrir_independent_sessions_and_resets_exact_pcm() {
    for rate in [24_000, 44_100, 48_000, 96_000] {
        let c = custom(sofa_fixture::custom_hdf5_sofa_fixture(rate, false));
        let p = StaticBinauralPreparer::new(
            c.binaural.as_ref().unwrap(),
            SofaLoadLimits::default(),
            LIMIT,
        )
        .unwrap();
        let mut warm = with_prep(c.clone(), &p);
        let fresh = decode(&mut OpenJocSession::new(c.clone()).unwrap(), 9180);
        assert_eq!(decode(&mut warm, 9180), fresh);
        warm.try_reset().unwrap();
        assert_eq!(
            decode(&mut warm, -5678),
            decode(&mut OpenJocSession::new(c.clone()).unwrap(), -5678)
        );
        std::thread::scope(|scope| {
            let p1 = p.clone();
            let c1 = c.clone();
            let p2 = p.clone();
            let c2 = c.clone();
            let a = scope.spawn(move || decode(&mut with_prep(c1, &p1), 1200));
            let b = scope.spawn(move || decode(&mut with_prep(c2, &p2), 3900));
            assert_eq!(
                a.join().unwrap(),
                decode(&mut OpenJocSession::new(c.clone()).unwrap(), 1200)
            );
            assert_eq!(
                b.join().unwrap(),
                decode(&mut OpenJocSession::new(c.clone()).unwrap(), 3900)
            );
        });
    }
}
#[test]
fn mismatch_and_limits_cannot_be_bypassed_with_prepared_handle() {
    let c = custom(sofa_fixture::custom_sofa_fixture());
    let limits = SofaLoadLimits::default();
    let p = StaticBinauralPreparer::new(c.binaural.as_ref().unwrap(), limits, LIMIT).unwrap();
    assert!(p.tap_payload_bytes() > 0);
    assert!(
        StaticBinauralPreparer::new(
            c.binaural.as_ref().unwrap(),
            limits,
            p.tap_payload_bytes() - 1
        )
        .is_err()
    );
    assert!(
        StaticBinauralPreparer::new(c.binaural.as_ref().unwrap(), limits, p.tap_payload_bytes())
            .is_ok()
    );
    let smaller_limits = SofaLoadLimits {
        max_file_bytes: 1,
        ..limits
    };
    assert_eq!(
        StaticBinauralPreparer::new(c.binaural.as_ref().unwrap(), smaller_limits, LIMIT)
            .unwrap_err(),
        OpenJocSession::new_with_sofa_load_limits(c.clone(), smaller_limits).unwrap_err()
    );
    assert!(
        OpenJocSession::new_with_static_binaural_preparer(c.clone(), p.clone(), smaller_limits)
            .is_err()
    );
    for v in [
        custom(sofa_fixture::custom_sofa_fixture_with_delay(1.0)),
        custom(vec![0xff; 1024]),
        {
            let mut x = c.clone();
            x.binaural.as_mut().unwrap().virtual_layout = "7.1.4".into();
            x
        },
        {
            let mut x = c.clone();
            x.binaural.as_mut().unwrap().lfe_policy = BinauralLfePolicy::Exclude;
            x
        },
        OpenJocConfig::default(),
    ] {
        assert!(OpenJocSession::new_with_static_binaural_preparer(v, p.clone(), limits).is_err());
    }
    let malformed = custom(sofa_fixture::custom_hdf5_sofa_fixture(48000, true));
    assert_eq!(
        StaticBinauralPreparer::new(malformed.binaural.as_ref().unwrap(), limits, LIMIT)
            .unwrap_err(),
        OpenJocSession::new(malformed).unwrap_err()
    );
}
#[cfg(feature = "embedded-builtin-hrtf")]
#[test]
fn borrowed_external_resource_validates_registry_and_is_not_saved_as_raw_bytes() {
    let preset = BuiltinHrtf::SadieD1Ku100;
    let bc = BinauralConfig::builtin(preset, "7.1.4");
    let asset = openjoc_sofa::builtin_hrtf_asset_bytes(preset).unwrap();
    let mut wrong = asset.to_vec();
    wrong[1024] ^= 1;
    assert!(StaticBinauralPreparer::new_with_hrtf_asset(&bc, &wrong, LIMIT).is_err());
    assert!(StaticBinauralPreparer::new_with_hrtf_asset(&bc, &asset[..1024], LIMIT).is_err());
    let p = StaticBinauralPreparer::new_with_hrtf_asset(&bc, asset, LIMIT).unwrap();
    let c = OpenJocConfig {
        render_mode: RenderMode::Binaural,
        speaker_layout: "7.1.4".into(),
        binaural: Some(bc),
        ..OpenJocConfig::default()
    };
    let mut wrong = c.clone();
    wrong.binaural.as_mut().unwrap().builtin_hrtf = BuiltinHrtf::SadieD2Kemar;
    assert!(
        OpenJocSession::new_with_static_binaural_preparer(
            wrong,
            p.clone(),
            SofaLoadLimits::default()
        )
        .is_err()
    );
    assert_eq!(
        decode(&mut with_prep(c.clone(), &p), 0),
        decode(
            &mut OpenJocSession::new_with_hrtf_asset(c, asset).unwrap(),
            0
        )
    );
}

#[test]
fn prepared_hrtf_does_not_bind_or_share_unrelated_decoder_state() {
    let mut c = custom(sofa_fixture::custom_sofa_fixture());
    let p = StaticBinauralPreparer::new(
        c.binaural.as_ref().unwrap(),
        SofaLoadLimits::default(),
        LIMIT,
    )
    .unwrap();
    c.dialnorm = openjoc_api::DialnormMode::Analog;
    c.drc = openjoc_api::DrcPolicy::Disabled;
    assert_eq!(
        decode(&mut with_prep(c.clone(), &p), 1234),
        decode(&mut OpenJocSession::new(c).unwrap(), 1234)
    );
}

#[test]
fn equal_length_different_valid_sofa_is_not_a_prepared_cache_hit() {
    let original = sofa_fixture::custom_sofa_fixture();
    let changed = sofa_fixture::custom_sofa_fixture_with_delay(1.0);
    assert_ne!(original, changed);
    assert_eq!(original.len(), changed.len());
    let c = custom(original);
    let p = StaticBinauralPreparer::new(
        c.binaural.as_ref().unwrap(),
        SofaLoadLimits::default(),
        LIMIT,
    )
    .unwrap();
    let replacement = custom(changed);
    assert!(OpenJocSession::new(replacement.clone()).is_ok());
    assert!(
        OpenJocSession::new_with_static_binaural_preparer(
            replacement,
            p,
            SofaLoadLimits::default()
        )
        .is_err()
    );
}
