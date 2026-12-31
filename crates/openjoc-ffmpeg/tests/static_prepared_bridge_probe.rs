use openjoc_api::{
    BinauralConfig, BinauralLfePolicy, OpenJocConfig, RenderMode, SofaLoadLimits,
    StaticBinauralPreparer,
};
use openjoc_ffmpeg::{
    AccessUnitTrace, BridgeStatus, FfmpegDecoder, FfmpegFrame, JocClassification, PacketRef,
    Rational, ReceiveOutcome, TimestampPolicy,
};
const DATA: &[u8] = include_bytes!("fixtures/timestamps.ec3");
#[derive(Debug, PartialEq)]
struct FrameMetadata {
    pts: Option<i64>,
    duration: i64,
    samples: usize,
    sample_rate: u32,
    layout: String,
    labels: Vec<String>,
}
#[derive(Debug, PartialEq)]
struct Output {
    pcm: Vec<u32>,
    frames: Vec<FrameMetadata>,
    traces: Vec<AccessUnitTrace>,
    statuses: Vec<BridgeStatus>,
}
impl Output {
    fn append(&mut self, f: FfmpegFrame) {
        self.frames.push(FrameMetadata {
            pts: f.pts,
            duration: f.duration,
            samples: f.nb_samples,
            sample_rate: f.sample_rate,
            layout: f.channel_layout.name,
            labels: f.channel_layout.ffmpeg_order,
        });
        self.pcm
            .extend(f.interleaved_f32.into_iter().map(f32::to_bits));
    }
}
fn pkt(data: &[u8], pts: Option<i64>, dts: Option<i64>) -> PacketRef<'_> {
    PacketRef {
        data,
        pts,
        dts,
        duration: Some(1536),
        time_base: Rational::SAMPLE_TIME_BASE,
        stream_index: 0,
        discontinuity: false,
        preroll: false,
    }
}
fn decode(s: &mut FfmpegDecoder, origin: i64) -> Output {
    let mut out = Output {
        pcm: Vec::new(),
        frames: Vec::new(),
        traces: Vec::new(),
        statuses: Vec::new(),
    };
    for (i, chunk) in DATA.chunks_exact(4096).enumerate() {
        let dts = Some(origin + i64::try_from(i).unwrap() * 1536);
        for (fragment, dts) in [(&chunk[..137], dts), (&chunk[137..], None)] {
            let status = s.send_packet(pkt(fragment, None, dts)).unwrap();
            assert_ne!(status, BridgeStatus::WouldBlock);
            out.statuses.push(status);
            loop {
                match s.receive_frame().unwrap() {
                    ReceiveOutcome::Frame(f) => out.append(f),
                    ReceiveOutcome::NeedMoreInput => break,
                    other => panic!("{other:?}"),
                }
            }
        }
    }
    out.statuses.push(s.drain().unwrap());
    let mut ended = false;
    for _ in 0..24 {
        match s.receive_frame().unwrap() {
            ReceiveOutcome::Frame(f) => out.append(f),
            ReceiveOutcome::NeedMoreInput => {}
            ReceiveOutcome::EndOfStream => {
                ended = true;
                break;
            }
            other @ ReceiveOutcome::NotJoc => panic!("{other:?}"),
        }
    }
    assert!(ended && out.pcm.iter().any(|x| x & 0x7fff_ffff != 0));
    out.traces = s.take_traces();
    out
}
#[test]
fn exact_limits_dts_policy_reset_and_admission_state_reuse() {
    for bytes in [
        include_bytes!("fixtures/sofa-latency/24000.sofa"),
        include_bytes!("fixtures/sofa-latency/48000.sofa"),
    ] {
        let c = OpenJocConfig {
            render_mode: RenderMode::Binaural,
            speaker_layout: "5.1".into(),
            binaural: Some(BinauralConfig::from_sofa_bytes(
                bytes.to_vec(),
                "5.1",
                BinauralLfePolicy::EqualPowerDualMono,
            )),
            ..OpenJocConfig::default()
        };
        let limits = SofaLoadLimits {
            max_file_bytes: bytes.len() as u64 + 1024,
            ..SofaLoadLimits::default()
        };
        let prep =
            StaticBinauralPreparer::new(c.binaural.as_ref().unwrap(), limits, 1 << 20).unwrap();
        assert!(
            FfmpegDecoder::with_static_binaural_preparer(
                c.clone(),
                TimestampPolicy::PtsOnly,
                prep.clone(),
                SofaLoadLimits::default()
            )
            .is_err()
        );
        for policy in [TimestampPolicy::PtsOnly, TimestampPolicy::PtsThenDts] {
            let mut base = FfmpegDecoder::with_timestamp_policy(c.clone(), policy).unwrap();
            let mut cached = FfmpegDecoder::with_static_binaural_preparer(
                c.clone(),
                policy,
                prep.clone(),
                limits,
            )
            .unwrap();
            assert_eq!(
                base.effective_config_fingerprint(),
                cached.effective_config_fingerprint()
            );
            assert_eq!(
                base.effective_config_descriptor(),
                cached.effective_config_descriptor()
            );
            assert_eq!(base.latency_samples(), cached.latency_samples());
            assert_eq!(cached.classification(), JocClassification::Unknown);
            let old = decode(&mut base, 9021);
            let new = decode(&mut cached, 9021);
            assert_eq!(old, new);
            match policy {
                TimestampPolicy::PtsOnly => assert!(new.frames.iter().all(|f| f.pts.is_none())),
                TimestampPolicy::PtsThenDts => assert_eq!(new.frames[0].pts, Some(9021)),
            }
            for s in [&mut base, &mut cached] {
                s.try_reset().unwrap();
            }
            assert_eq!(
                base.send_packet(pkt(&DATA[..101], None, Some(-2000))),
                cached.send_packet(pkt(&DATA[..101], None, Some(-2000)))
            );
            assert_eq!(base.drain().unwrap_err(), cached.drain().unwrap_err());
            for s in [&mut base, &mut cached] {
                s.try_reset().unwrap();
            }
            assert_eq!(decode(&mut base, -4789), decode(&mut cached, -4789));
        }
    }
}
