// pattern: Behavior Test

use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn export(path: &Path, output: &Path, options: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_openjoc"))
        .arg("export-adm")
        .arg(path)
        .arg("-o")
        .arg(output)
        .args(options)
        .output()
        .unwrap()
}

fn report(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path.with_extension("adm-report.json")).unwrap()).unwrap()
}

#[test]
fn one_gain_for_rows_and_lfe_preserves_metadata_and_strict_default() {
    let dir = std::env::temp_dir().join(format!("openjoc-adm-peak-test-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let result = std::panic::catch_unwind(|| run_cases(&dir));
    fs::remove_dir_all(&dir).unwrap();
    if let Err(error) = result {
        std::panic::resume_unwind(error);
    }
}

fn run_cases(dir: &Path) {
    let mut scene: Value =
        serde_json::from_str(include_str!("../fixtures/adm/reconstructed-scene.json")).unwrap();
    scene["base_lfe_pcm"] = json!([0.5, -0.5, 0.0, 2.0, 0.0, 0.0, -1.0, 0.0]);
    scene["reconstruction_basis"]["rows"][0][5] = json!(1.0145567464729621);
    let input = dir.join("input.json");
    fs::write(&input, serde_json::to_vec(&scene).unwrap()).unwrap();
    let output = dir.join("output.wav");
    let strict = export(&input, &output, &[]);
    assert!(!strict.status.success());
    assert!(String::from_utf8_lossy(&strict.stderr).contains("output-range"));
    assert!(!output.exists() && !output.with_extension("adm-report.json").exists());

    let normalized = export(&input, &output, &["--normalize-peak", "0"]);
    assert!(
        normalized.status.success(),
        "{}",
        String::from_utf8_lossy(&normalized.stderr)
    );
    let normalized_report = report(&output);
    assert_eq!(normalized_report["peak_attenuation"]["gain_linear"], 0.5);
    assert_eq!(normalized_report["pcm_headroom_census"]["peak_abs"], 2.0);

    // Independently pre-scale every input sample; the complete ADM BWF,
    // including the bed layout/placeholders and all metadata, must match.
    for row in scene["reconstruction_basis"]["rows"]
        .as_array_mut()
        .unwrap()
    {
        for sample in row.as_array_mut().unwrap() {
            *sample = json!(sample.as_f64().unwrap() * 0.5);
        }
    }
    for sample in scene["base_lfe_pcm"].as_array_mut().unwrap() {
        *sample = json!(sample.as_f64().unwrap() * 0.5);
    }
    fs::write(&input, serde_json::to_vec(&scene).unwrap()).unwrap();
    let expected = dir.join("expected.wav");
    assert!(export(&input, &expected, &[]).status.success());
    assert!(report(&expected).get("peak_attenuation").is_none());
    assert_eq!(fs::read(&output).unwrap(), fs::read(&expected).unwrap());

    let quiet = dir.join("unchanged.wav");
    assert!(
        export(&input, &quiet, &["--normalize-peak", "0"])
            .status
            .success()
    );
    assert_eq!(report(&quiet)["peak_attenuation"]["gain_linear"], 1.0);
    assert_eq!(fs::read(&quiet).unwrap(), fs::read(&expected).unwrap());

    // Inspect real signed PCM24 bytes via the WAVE decoder. In the quiet
    // case the old float-domain ceiling alone rounded to 9 counts, too loud.
    let input_samples = [1.0, -1.0, 0.5, -0.5, 0.0, 0.25, -0.125, 0.0];
    scene["reconstruction_basis"]["rows"][0] = json!(input_samples);
    fs::write(&input, serde_json::to_vec(&scene).unwrap()).unwrap();
    for (text, dbfs) in [("-1", -1.0_f64), ("-119.8", -119.8)] {
        let output = dir.join(format!("pcm24{text}.wav"));
        assert!(
            export(&input, &output, &["--normalize-peak", text])
                .status
                .success()
        );
        let decoded = openjoc_wave::decode(&fs::read(&output).unwrap()).unwrap();
        let nominal = 10_f64.powf(dbfs / 20.0);
        let allowed = (nominal * 8_388_608.0).floor() / 8_388_608.0;
        let samples = decoded.channels.iter().flatten().copied();
        let max = samples.clone().fold(0.0_f64, f64::max);
        let min = samples.fold(0.0_f64, f64::min);
        assert_eq!(max, allowed);
        assert_eq!(min, -allowed);
        assert!(max <= nominal && -min <= nominal);
    }

    // The compressed fixture also exercises the extra bounded decode pass, not
    // just the materialized ObjectScene path. It has legal Base LFE overshoot.
    let ec3 = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/timestamps.ec3");
    let raw = dir.join("raw.wav");
    assert!(!export(&ec3, &raw, &[]).status.success());
    let normalized = export(&ec3, &raw, &["--normalize-peak", "0"]);
    assert!(
        normalized.status.success(),
        "{}",
        String::from_utf8_lossy(&normalized.stderr)
    );
    let r = report(&raw);
    assert_eq!(r["duration_samples"], 9216);
    assert_eq!(r["sample_rate"], 48_000);
    assert!(r["peak_attenuation"]["input_sample_peak"].as_f64().unwrap() > 1.0);
    assert_eq!(
        r["peak_attenuation"]["input_sample_peak"],
        r["pcm_headroom_census"]["peak_abs"]
    );

    for target in ["NaN", "inf", "1", "-121"] {
        assert!(
            !export(
                &input,
                &dir.join("invalid.wav"),
                &["--normalize-peak", target]
            )
            .status
            .success()
        );
    }
}

#[test]
fn normalize_peak_spellings_share_the_same_cli_contract() {
    let dir = std::env::temp_dir().join(format!("openjoc-adm-peak-args-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let result = std::panic::catch_unwind(|| {
        let input =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/adm/reconstructed-scene.json");
        let out = dir.join("output.wav");
        for target in ["-120", "-1", "0"] {
            let attached = format!("--normalize-peak={target}");
            let before = export(&input, &out, &["--overwrite", "--normalize-peak", target]);
            assert!(
                before.status.success(),
                "{}",
                String::from_utf8_lossy(&before.stderr)
            );
            let wav = fs::read(&out).unwrap();
            let report = fs::read(out.with_extension("adm-report.json")).unwrap();
            let after = export(&input, &out, &[&attached, "--overwrite"]);
            assert!(
                after.status.success(),
                "{}",
                String::from_utf8_lossy(&after.stderr)
            );
            assert_eq!(wav, fs::read(&out).unwrap());
            assert_eq!(
                report,
                fs::read(out.with_extension("adm-report.json")).unwrap()
            );
        }
        let invalid = dir.join("invalid.wav");
        for value in ["", "1", "-121", "NaN", "inf", "abc"] {
            let attached = format!("--normalize-peak={value}");
            let a = export(&input, &invalid, &["--normalize-peak", value]);
            let b = export(&input, &invalid, &[&attached]);
            assert!(!a.status.success());
            assert_eq!(a.status, b.status);
            assert_eq!(a.stderr, b.stderr);
        }
        for options in [
            &["--normalize-peak=-1", "--normalize-peak=-2"][..],
            &["--normalize-peak", "-1", "--normalize-peak=-2"][..],
            &["--normalize-peak=-1", "--normalize-peak", "-2"][..],
        ] {
            let failure = export(&input, &invalid, options);
            assert!(!failure.status.success());
            assert!(String::from_utf8_lossy(&failure.stderr).contains("only once"));
        }
        for options in [&["--normalize-peak"][..], &["--normalize-peaks=-1"][..]] {
            let failure = export(&input, &invalid, options);
            assert!(!failure.status.success());
            assert!(String::from_utf8_lossy(&failure.stderr).contains("usage:"));
        }
        assert!(!invalid.exists());
        assert!(!invalid.with_extension("adm-report.json").exists());
    });
    fs::remove_dir_all(&dir).unwrap();
    if let Err(error) = result {
        std::panic::resume_unwind(error);
    }
}
