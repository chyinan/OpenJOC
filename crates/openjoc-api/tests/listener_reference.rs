use openjoc_api::{
    BinauralConfig, BuiltinHrtf, ListenerOrientation as Pose, OpenJocConfig, OpenJocPacket,
    OpenJocPcmFrame, OpenJocSession, OpenJocStatus, RenderMode,
    listener_reference::{
        ListenerReferenceController as Reference, ListenerReferenceError as Error,
        ListenerReferenceMode as Mode, RecenterScope as Scope,
    },
};
use std::time::Duration;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}
fn axis(i: usize, degrees: f64) -> Pose {
    let (s, c) = (degrees.to_radians() * 0.5).sin_cos();
    let mut q = [0.; 4];
    q[i] = s;
    q[3] = c;
    Pose::new(q[0], q[1], q[2], q[3]).unwrap()
}
fn mul(a: Pose, b: Pose) -> Pose {
    let [ax, ay, az, aw] = a.as_xyzw();
    let [bx, by, bz, bw] = b.as_xyzw();
    Pose::new(
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
        aw * bw - ax * bx - ay * by - az * bz,
    )
    .unwrap()
}
// Independent oracle via scalar product, avoiding the implementation's
// relative rotation product for angular comparisons (except test construction).
fn angle(a: Pose, b: Pose) -> f64 {
    let dot = a
        .as_xyzw()
        .iter()
        .zip(b.as_xyzw())
        .map(|(x, y)| x * y)
        .sum::<f64>();
    2. * dot.abs().clamp(0., 1.).acos()
}
fn close(a: Pose, b: Pose) {
    assert!(angle(a, b) < 1e-6, "{a:?} versus {b:?}");
}
fn default_anchored() -> Reference {
    Reference::new(Mode::WorldLocked, ms(250)).unwrap()
}
fn adaptive(scope: Scope, dwell: u64) -> Reference {
    Reference::new(
        Mode::Adaptive {
            scope,
            dwell: ms(dwell),
            time_constant: ms(4000),
            stillness_angle: 0.015,
        },
        ms(250),
    )
    .unwrap()
}
fn accept(r: &mut Reference, t: u64, p: Pose) -> Pose {
    r.observe(p, ms(t), ms(t)).unwrap()
}

#[test]
fn startup_calibrates_observed_pose_and_identity_reference_preserves_bits() {
    let mut r = default_anchored();
    assert_eq!(r.orientation_at(ms(0)), None);
    assert_eq!(accept(&mut r, 10, axis(2, 30.)), Pose::IDENTITY);
    close(accept(&mut r, 50, axis(2, 90.)), axis(2, 60.));
    let initial = r.reference().unwrap();
    for i in 1..=100 {
        accept(&mut r, 50 + i * 10, axis(1, i as f64));
        assert_eq!(r.reference(), Some(initial));
    }
    // A reference of mathematical identity must not be an extra rounding
    // step on already normalized user input.
    let mut r = default_anchored();
    accept(&mut r, 0, Pose::IDENTITY);
    let pose = Pose::new(0.2345, 0.1337, -0.2312, 0.9121).unwrap();
    let bits = |p: Pose| p.as_xyzw().map(f64::to_bits);
    assert_eq!(bits(accept(&mut r, 10, pose)), bits(pose));
    assert_eq!(bits(r.orientation_at(ms(10)).unwrap()), bits(pose));
}

#[test]
fn manual_recenter_uses_matching_fresh_sample_transactionally() {
    let mut r = default_anchored();
    assert_eq!(accept(&mut r, 100, axis(2, 20.)), Pose::IDENTITY);
    close(accept(&mut r, 120, axis(2, 50.)), axis(2, 30.));
    let before = r.reference();
    r.request_recenter(ms(125), ms(140)).unwrap();
    assert_eq!(r.orientation_at(ms(140)), None);
    assert_eq!(
        r.observe(axis(2, 60.), ms(124), ms(145)),
        Err(Error::SampleBeforeRecenter)
    );
    assert_eq!(r.reference(), before);
    assert_eq!(
        r.observe(axis(2, 70.), ms(150), ms(155)).unwrap(),
        Pose::IDENTITY
    );
    assert_eq!(
        r.request_recenter(ms(125), ms(156)),
        Err(Error::InvalidRecenterTime)
    );
    let accepted = accept(&mut r, 160, axis(2, 80.));
    close(accepted, axis(2, 10.));
    let zero = r.reference();
    assert_eq!(
        r.observe(axis(2, 90.), ms(160), ms(170)),
        Err(Error::NonIncreasingSample)
    );
    assert_eq!(
        r.observe(axis(2, 90.), ms(300), ms(290)),
        Err(Error::FutureSample)
    );
    assert_eq!(
        r.observe(axis(2, 90.), ms(161), ms(500)),
        Err(Error::StaleSample)
    );
    // Errors do not change the accepted observation *or* host clock.
    assert_eq!(r.reference(), zero);
    assert_eq!(r.orientation_at(ms(160)), Some(accepted));
    assert_eq!(
        r.set_playout_active(true, ms(159)),
        Err(Error::ClockWentBackwards)
    );
}

#[test]
fn playout_seek_preserves_reference_source_change_clears_it() {
    let mut r = default_anchored();
    r.set_playout_active(true, ms(0)).unwrap();
    accept(&mut r, 10, axis(2, 30.));
    let relative = accept(&mut r, 50, axis(2, 60.));
    r.playout_discontinuity(ms(50)).unwrap();
    assert_eq!(r.orientation_at(ms(50)), None);
    assert_eq!(
        r.observe(axis(2, 60.), ms(50), ms(51)),
        Err(Error::NonIncreasingSample)
    );
    assert_eq!(
        r.observe(axis(2, 80.), ms(49), ms(55)),
        Err(Error::NonIncreasingSample)
    );
    assert_eq!(accept(&mut r, 60, axis(2, 60.)), relative);
    r.playout_discontinuity(ms(70)).unwrap();
    assert_eq!(
        r.observe(axis(2, 80.), ms(65), ms(75)),
        Err(Error::SampleBeforeDiscontinuity)
    );
    r.clear_reference();
    assert_eq!(r.reference(), None);
    assert_eq!(accept(&mut r, 0, axis(2, -95.)), Pose::IDENTITY);
}

#[test]
fn adaptive_dwell_measures_elapsed_time_not_callback_count() {
    let head = axis(2, 60.);
    for step in [5, 10, 20, 50, 100] {
        let mut r = adaptive(Scope::Full, 600);
        r.set_playout_active(true, ms(0)).unwrap();
        accept(&mut r, 0, Pose::IDENTITY);
        for t in (100..=4700).step_by(step) {
            let q = accept(&mut r, t, head);
            if t <= 700 {
                close(q, head);
            }
        }
        let target = angle(r.orientation_at(ms(4700)).unwrap(), Pose::IDENTITY);
        assert!((target - 60f64.to_radians() / std::f64::consts::E).abs() < 1e-9);
    }
}

#[test]
fn gaps_pause_and_repeated_notifications_do_not_credit_unobserved_playout() {
    let mut r = adaptive(Scope::Full, 600);
    r.set_playout_active(true, ms(0)).unwrap();
    accept(&mut r, 0, Pose::IDENTITY);
    let head = axis(2, 30.);
    for t in (50..=500).step_by(50) {
        close(accept(&mut r, t, head), head);
    }
    assert!(r.orientation_at(ms(1000)).is_none());
    close(accept(&mut r, 10_000, head), head);
    r.set_playout_active(false, ms(10_000)).unwrap();
    for t in (10_050..=18_000).step_by(50) {
        close(accept(&mut r, t, head), head);
    }
    r.set_playout_active(true, ms(18_010)).unwrap();
    for t in (18_050..=18_650).step_by(50) {
        r.set_playout_active(true, ms(t)).unwrap();
        close(accept(&mut r, t, head), head);
    }
    assert!(angle(accept(&mut r, 18_700, head), Pose::IDENTITY) < 30f64.to_radians());
    // A pose sampled before resume but delivered afterwards may be rendered,
    // but cannot start or extend the play-time dwell interval.
    r.set_playout_active(false, ms(18_750)).unwrap();
    r.set_playout_active(true, ms(18_850)).unwrap();
    let reference = r.reference();
    r.observe(head, ms(18_800), ms(18_860)).unwrap();
    for t in (18_900..=19_500).step_by(50) {
        accept(&mut r, t, head);
    }
    assert_eq!(r.reference(), reference);
}

#[test]
fn roll_only_motion_and_quaternion_sign_changes_use_full_rotation_metric() {
    let mut r = adaptive(Scope::Full, 600);
    r.set_playout_active(true, ms(0)).unwrap();
    accept(&mut r, 0, Pose::IDENTITY);
    for t in (50..=3000).step_by(50) {
        let q = axis(1, t as f64 / 100.);
        close(accept(&mut r, t, q), q);
    }
    let q = axis(1, 30.);
    for t in (3050..=7600).step_by(50) {
        let [neg_x, neg_y, neg_z, neg_w] = q.as_xyzw().map(|value| -value);
        let equivalent = Pose::new(neg_x, neg_y, neg_z, neg_w).unwrap();
        accept(&mut r, t, if t % 100 == 0 { q } else { equivalent });
    }
    assert!(angle(r.orientation_at(ms(7600)).unwrap(), Pose::IDENTITY) < 15f64.to_radians());
}

#[test]
fn heading_scope_retains_tilt_and_freezes_near_vertical() {
    let mut r = adaptive(Scope::Heading, 3000);
    r.set_playout_active(true, ms(0)).unwrap();
    accept(&mut r, 0, Pose::IDENTITY);
    let tilt = mul(axis(0, 20.), axis(1, 35.));
    let head = mul(axis(2, 60.), tilt);
    for t in (50..=45_000).step_by(50) {
        accept(&mut r, t, head);
    }
    assert!(angle(r.orientation_at(ms(45_000)).unwrap(), tilt) < 1e-4);
    let mut v = adaptive(Scope::Heading, 600);
    v.set_playout_active(true, ms(0)).unwrap();
    accept(&mut v, 0, Pose::IDENTITY);
    let vertical = mul(axis(2, 80.), axis(0, 90.));
    for t in (50..=10_000).step_by(50) {
        close(accept(&mut v, t, vertical), vertical);
    }
    assert_eq!(v.reference(), Some(Pose::IDENTITY));
}

#[test]
fn wrap_shortest_arc_and_no_reference_drift_in_calibrated_stillness() {
    let mut r = adaptive(Scope::Full, 600);
    r.set_playout_active(true, ms(0)).unwrap();
    let start = axis(2, 179.);
    accept(&mut r, 0, start);
    for t in (10..=20_000).step_by(10) {
        assert_eq!(accept(&mut r, t, start), Pose::IDENTITY);
        assert_eq!(r.reference(), Some(start));
    }
    let across = axis(2, -179.);
    close(accept(&mut r, 20_010, across), axis(2, 2.));
    for t in (20_020..=24_610).step_by(10) {
        accept(&mut r, t, across);
    }
    assert!(
        (angle(r.orientation_at(ms(24_610)).unwrap(), Pose::IDENTITY)
            - 2f64.to_radians() / std::f64::consts::E)
            .abs()
            < 1e-8
    );
}

#[test]
fn explicit_invalid_parameters_fail() {
    for angle in [0., -1., std::f64::consts::PI, f64::NAN, f64::INFINITY] {
        assert_eq!(
            Reference::new(
                Mode::Adaptive {
                    scope: Scope::Full,
                    dwell: ms(600),
                    time_constant: ms(4000),
                    stillness_angle: angle
                },
                ms(250)
            )
            .unwrap_err(),
            Error::InvalidStillnessAngle
        );
    }
    assert_eq!(
        Reference::new(Mode::WorldLocked, Duration::ZERO).unwrap_err(),
        Error::ZeroPoseAge
    );
    assert_eq!(
        Reference::new(
            Mode::Adaptive {
                scope: Scope::Full,
                dwell: Duration::ZERO,
                time_constant: ms(4000),
                stillness_angle: 0.015
            },
            ms(250)
        )
        .unwrap_err(),
        Error::ZeroDwell
    );
    assert_eq!(
        Reference::new(
            Mode::Adaptive {
                scope: Scope::Full,
                dwell: ms(600),
                time_constant: Duration::ZERO,
                stillness_angle: 0.015
            },
            ms(250)
        )
        .unwrap_err(),
        Error::ZeroTimeConstant
    );
}

#[derive(Default, Debug, PartialEq, Eq)]
struct Capture {
    bits: Vec<u32>,
    samples: Vec<i64>,
}
fn config(hrtf: BuiltinHrtf) -> OpenJocConfig {
    OpenJocConfig {
        render_mode: RenderMode::Binaural,
        speaker_layout: "7.1.4".into(),
        binaural: Some(BinauralConfig::builtin(hrtf, "7.1.4")),
        ..OpenJocConfig::default()
    }
}
fn gather(session: &mut OpenJocSession, pull: bool, c: &mut Capture) {
    let mut receive = || {
        if pull {
            session.receive_binaural_frame().unwrap()
        } else {
            session.receive_frame()
        }
    };
    while let Some(OpenJocPcmFrame {
        pts_samples,
        interleaved_f32,
        sample_count,
        sample_rate,
        channel_count,
        ..
    }) = receive()
    {
        assert_eq!((sample_rate, channel_count), (48_000, 2));
        let pts = pts_samples.unwrap();
        c.samples
            .extend((0..sample_count).map(|i| pts + i64::try_from(i).unwrap()));
        c.bits.extend(interleaved_f32.iter().map(|v| v.to_bits()));
    }
}
fn submit(session: &mut OpenJocSession, pose: Pose, seq: u64) {
    let prep = session.listener_orientation_preparer().unwrap();
    let update = prep
        .prepare(
            pose,
            session.listener_orientation_stream_epoch().unwrap(),
            seq,
        )
        .unwrap();
    assert_eq!(
        session
            .apply_prepared_listener_orientation(update)
            .unwrap()
            .accepted_sequence,
        seq
    );
}
fn decode(session: &mut OpenJocSession, pull: bool) -> Capture {
    // Certified synthetic consecutive AU fixture documented in TIMESTAMPS.md.
    let bytes = include_bytes!("fixtures/timestamps.ec3");
    let mut c = Capture::default();
    for (i, au) in bytes.chunks_exact(4096).enumerate() {
        session
            .push_packet(OpenJocPacket {
                data: au,
                pts_samples: Some(-4000 + i64::try_from(i).unwrap() * 1536),
                discontinuity: false,
                preroll: false,
            })
            .unwrap();
        gather(session, pull, &mut c);
    }
    loop {
        let result = session.drain().unwrap();
        gather(session, pull, &mut c);
        if result == OpenJocStatus::EndOfStream {
            break;
        }
    }
    assert!(session.is_drained());
    assert!(!matches!(c.bits.as_slice(), []));
    assert_eq!(c.bits.len(), c.samples.len() * 2);
    c
}

#[test]
fn unchanged_default_identity_and_explicit_fixed_pcm_use_existing_public_renderer() {
    for hrtf in [BuiltinHrtf::SadieD1Ku100, BuiltinHrtf::SadieD2Kemar] {
        let cfg = config(hrtf);
        let mut default = OpenJocSession::new(cfg.clone()).unwrap();
        assert!(default.listener_orientation_preparer().is_none());
        let static_pcm = decode(&mut default, false);
        let mut dynamic =
            OpenJocSession::new_with_listener_orientation_pull(cfg.clone(), 128).unwrap();
        let mut r = default_anchored();
        let initial = accept(&mut r, 0, axis(2, 30.));
        assert_eq!(initial, Pose::IDENTITY);
        submit(&mut dynamic, initial, 1);
        assert_eq!(static_pcm, decode(&mut dynamic, true));
        let mut control =
            OpenJocSession::new_with_listener_orientation_pull(cfg.clone(), 128).unwrap();
        let p = mul(axis(2, 12.), axis(0, 5.));
        submit(&mut control, p, 1);
        let expected = decode(&mut control, true);
        assert_ne!(expected.bits, static_pcm.bits);
        let mut helper = OpenJocSession::new_with_listener_orientation_pull(cfg, 128).unwrap();
        let mut r = default_anchored();
        accept(&mut r, 0, Pose::IDENTITY);
        assert_eq!(
            accept(&mut r, 100, p).as_xyzw().map(f64::to_bits),
            p.as_xyzw().map(f64::to_bits)
        );
        submit(&mut helper, r.orientation_at(ms(100)).unwrap(), 1);
        assert_eq!(expected, decode(&mut helper, true));
    }
}

#[test]
fn fresh_pose_is_reapplied_in_new_epoch_without_recalibrating() {
    let mut r = default_anchored();
    accept(&mut r, 0, axis(2, 30.));
    let target = accept(&mut r, 50, axis(2, 60.));
    let mut session =
        OpenJocSession::new_with_listener_orientation_pull(config(BuiltinHrtf::SadieD1Ku100), 128)
            .unwrap();
    let prep = session.listener_orientation_preparer().unwrap();
    let old = session.listener_orientation_stream_epoch().unwrap();
    let stale = prep.prepare(target, old, 1).unwrap();
    r.playout_discontinuity(ms(60)).unwrap();
    session.try_reset().unwrap();
    let next = session.listener_orientation_stream_epoch().unwrap();
    assert_eq!(next, old + 1);
    assert!(session.apply_prepared_listener_orientation(stale).is_err());
    assert!(r.orientation_at(ms(60)).is_none());
    assert_eq!(accept(&mut r, 70, axis(2, 60.)), target);
    let mut expected =
        OpenJocSession::new_with_listener_orientation_pull(config(BuiltinHrtf::SadieD1Ku100), 128)
            .unwrap();
    submit(&mut expected, target, 1);
    submit(&mut session, target, 1);
    assert_eq!(decode(&mut expected, true), decode(&mut session, true));
}

#[test]
fn changing_policy_retains_calibration_and_restarts_dwell() {
    let mut r = default_anchored();
    r.set_playout_active(true, ms(0)).unwrap();
    accept(&mut r, 0, axis(2, 20.));
    let p = axis(2, 60.);
    for t in (50..=4000).step_by(50) {
        accept(&mut r, t, p);
    }
    let before = r.reference();
    let locked = r.orientation_at(ms(4000));
    r.set_mode(
        Mode::Adaptive {
            scope: Scope::Full,
            dwell: ms(600),
            time_constant: ms(4000),
            stillness_angle: 0.015,
        },
        ms(4000),
    )
    .unwrap();
    assert_eq!(r.reference(), before);
    assert_eq!(r.orientation_at(ms(4000)), locked);
    for t in (4050..=4650).step_by(50) {
        accept(&mut r, t, p);
        assert_eq!(r.reference(), before);
    }
    accept(&mut r, 4700, p);
    let adapted = r.reference();
    assert_ne!(adapted, before);
    r.set_mode(Mode::WorldLocked, ms(4700)).unwrap();
    for t in (4750..=9000).step_by(50) {
        accept(&mut r, t, p);
        assert_eq!(r.reference(), adapted);
    }
}

#[test]
fn adaptive_reference_uses_same_pcm_and_timeline_until_explicit_adaptation() {
    let cfg = config(BuiltinHrtf::SadieD1Ku100);
    let mut anchored =
        OpenJocSession::new_with_listener_orientation_pull(cfg.clone(), 128).unwrap();
    let mut dynamic = OpenJocSession::new_with_listener_orientation_pull(cfg, 128).unwrap();
    let mut locked = default_anchored();
    let mut adapt = adaptive(Scope::Full, 600);
    locked.set_playout_active(true, ms(0)).unwrap();
    adapt.set_playout_active(true, ms(0)).unwrap();
    let bytes = include_bytes!("fixtures/joc.lifecycle.ec3");
    assert_eq!(bytes.len() % 4096, 0);
    let mut a = Capture::default();
    let mut b = Capture::default();
    let mut seq_a = 0;
    let mut seq_b = 0;
    let mut previous_a = None;
    let mut previous_b = None;
    for (index, data) in bytes.chunks_exact(4096).take(48).enumerate() {
        let now = u64::try_from(index).unwrap() * 32;
        let pose = if index == 0 {
            Pose::IDENTITY
        } else {
            axis(2, 30.)
        };
        for (r, session, last, seq, capture) in [
            (
                &mut locked,
                &mut anchored,
                &mut previous_a,
                &mut seq_a,
                &mut a,
            ),
            (
                &mut adapt,
                &mut dynamic,
                &mut previous_b,
                &mut seq_b,
                &mut b,
            ),
        ] {
            let target = accept(r, now, pose);
            if last.is_none_or(|p| angle(p, target) >= 0.015) {
                *seq += 1;
                submit(session, target, *seq);
                *last = Some(target);
            }
            session
                .push_packet(OpenJocPacket {
                    data,
                    pts_samples: Some(i64::try_from(index).unwrap() * 1536),
                    discontinuity: false,
                    preroll: false,
                })
                .unwrap();
            gather(session, true, capture);
        }
        if now <= 632 {
            assert_eq!(a, b);
        }
    }
    for (session, capture) in [(&mut anchored, &mut a), (&mut dynamic, &mut b)] {
        loop {
            let result = session.drain().unwrap();
            gather(session, true, capture);
            if result == OpenJocStatus::EndOfStream {
                break;
            }
        }
        assert!(capture.bits.iter().all(|v| f32::from_bits(*v).is_finite()));
    }
    assert_eq!(a.samples, b.samples);
    assert_eq!(a.bits.len(), b.bits.len());
    assert_ne!(a.bits, b.bits);
    assert!(seq_b > seq_a && seq_a == 2);
}
