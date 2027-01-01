// pattern: Behavior Test

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    time::{SystemTime, UNIX_EPOCH},
};

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "openjoc-adm-positions-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}
fn command(command: &str, input: &Path, out: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_openjoc"))
        .arg(command)
        .arg(input)
        .arg("-o")
        .arg(out)
        .args(args)
        .output()
        .unwrap()
}
fn ok(result: &Output) {
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}
fn report(path: &Path) -> PathBuf {
    path.with_extension("adm-report.json")
}

#[test]
fn combined_has_identical_outputs_and_formats() {
    let dir = Scratch::new();
    let adm = dir.0.join("one.wav");
    let combined = dir.0.join("both.wav");
    let positions = dir.0.join("one.positions");
    let side = dir.0.join("both.positions");
    let side_arg = side.to_str().unwrap();
    for fixture_name in [
        "timestamps.ec3",
        "adm-positions-idx3.ec3",
        "adm-positions-short-flat7x.ec3",
        "adm-positions-sparse.ec3",
    ] {
        let source = fixture(fixture_name);
        for format in ["jsonl", "csv"] {
            ok(&command(
                "export-adm",
                &source,
                &adm,
                &["--overwrite", "--normalize-peak", "-1"],
            ));
            ok(&command(
                "export-positions",
                &source,
                &positions,
                &["--overwrite", "--format", format],
            ));
            let mut options = vec!["--overwrite", "--positions", side_arg];
            if format == "jsonl" {
                options.push("--normalize-peak=-1");
            } else {
                options.extend(["--normalize-peak", "-1", "--positions-format", format]);
            }
            ok(&command("export-adm", &source, &combined, &options));
            assert_eq!(fs::read(&adm).unwrap(), fs::read(&combined).unwrap());
            assert_eq!(
                fs::read(report(&adm)).unwrap(),
                fs::read(report(&combined)).unwrap()
            );
            let expected = fs::read(&positions).unwrap();
            assert_ne!(expected, [] as [u8; 0]);
            assert_eq!(expected, fs::read(&side).unwrap());
        }
    }
}
#[test]
fn combined_errors_preserve_all_destinations() {
    let dir = Scratch::new();
    let raw = dir.0.join("input.ec3");
    let valid = fs::read(fixture("timestamps.ec3")).unwrap();
    fs::write(&raw, &valid).unwrap();
    let adm = dir.0.join("both.wav");
    let report = report(&adm);
    let side = dir.0.join("positions.jsonl");
    let side_arg = side.to_str().unwrap();
    for p in [&adm, &report, &side] {
        fs::write(p, p.file_name().unwrap().to_str().unwrap()).unwrap();
    }
    let preserve = || {
        for p in [&adm, &report, &side] {
            assert_eq!(
                fs::read(p).unwrap(),
                p.file_name().unwrap().to_str().unwrap().as_bytes()
            );
        }
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 4);
    };
    let no_overwrite = command("export-adm", &raw, &adm, &["--positions", side_arg]);
    assert!(!no_overwrite.status.success());
    preserve();
    let invalid_args = [
        vec!["--positions", adm.to_str().unwrap()],
        vec!["--positions", report.to_str().unwrap()],
        vec!["--positions", raw.to_str().unwrap()],
        vec!["--positions", dir.0.to_str().unwrap()],
        vec!["--positions", side_arg, "--positions", side_arg],
        vec!["--positions-format", "jsonl"],
        vec!["--positions", side_arg, "--positions-format", "xyz"],
        vec!["--positions", side_arg, "--normalize-peak=-2"],
    ];
    for args in invalid_args {
        let result = command(
            "export-adm",
            &raw,
            &adm,
            &[&["--overwrite", "--normalize-peak", "-1"], args.as_slice()].concat(),
        );
        assert!(!result.status.success(), "{args:?}");
        preserve();
        assert_eq!(fs::read(&raw).unwrap(), valid);
    }
    let duplicate = command(
        "export-adm",
        &raw,
        &adm,
        &[
            "--overwrite",
            "--positions",
            side_arg,
            "--normalize-peak=-1",
            "--normalize-peak",
            "-2",
        ],
    );
    assert!(!duplicate.status.success());
    assert!(String::from_utf8_lossy(&duplicate.stderr).contains("may be supplied only once"));
    preserve();
    // Failure after reading valid prefix: not just argument rejection.
    let mut truncated = valid;
    truncated.pop();
    fs::write(&raw, truncated).unwrap();
    let failure = command(
        "export-adm",
        &raw,
        &adm,
        &[
            "--overwrite",
            "--normalize-peak",
            "-1",
            "--positions",
            side_arg,
        ],
    );
    assert!(!failure.status.success());
    preserve();
    // Known peak overflow is a decode-success / export-failure case.
    fs::copy(fixture("timestamps.ec3"), &raw).unwrap();
    let strict = command(
        "export-adm",
        &raw,
        &adm,
        &["--overwrite", "--positions", side_arg],
    );
    assert!(!strict.status.success());
    assert!(String::from_utf8_lossy(&strict.stderr).contains("output-range"));
    preserve();
    // The feature explicitly admits only raw compressed E-AC-3 for now.
    let wrong_kind = fixture("container/sine-1000hz-48k-3frames.mp4");
    let failure = command(
        "export-adm",
        &wrong_kind,
        &adm,
        &[
            "--overwrite",
            "--normalize-peak",
            "-1",
            "--positions",
            side_arg,
        ],
    );
    assert!(!failure.status.success());
    preserve();

    fs::remove_file(&adm).unwrap();
    fs::remove_file(&report).unwrap();
    let failure = command(
        "export-adm",
        &raw,
        &adm,
        &["--normalize-peak", "-1", "--positions", side_arg],
    );
    assert!(!failure.status.success());
    assert_eq!(fs::read(&side).unwrap(), b"positions.jsonl");
    assert!(!adm.exists() && !report.exists());
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 2);

    fs::remove_file(&side).unwrap();
    let mut truncated = fs::read(&raw).unwrap();
    truncated.pop();
    fs::write(&raw, truncated).unwrap();
    let failure = command(
        "export-adm",
        &raw,
        &adm,
        &["--normalize-peak", "-1", "--positions", side_arg],
    );
    assert!(!failure.status.success());
    assert!(!adm.exists() && !report.exists() && !side.exists());
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
}

#[cfg(unix)]
#[test]
fn combined_rejects_symbolic_and_hardlink_aliases() {
    use std::os::unix::fs::symlink;
    let dir = Scratch::new();
    let raw = dir.0.join("input.ec3");
    fs::copy(fixture("timestamps.ec3"), &raw).unwrap();
    let original = fs::read(&raw).unwrap();
    let adm = dir.0.join("both.wav");
    let report = report(&adm);
    fs::write(&adm, b"old-adm").unwrap();
    fs::write(&report, b"old-report").unwrap();
    let symlink_input = dir.0.join("input-link.ec3");
    let hardlink_input = dir.0.join("input-hard.ec3");
    let symlink_adm = dir.0.join("out-link.wav");
    let hardlink_report = dir.0.join("report-hard.json");
    symlink(&raw, &symlink_input).unwrap();
    fs::hard_link(&raw, &hardlink_input).unwrap();
    symlink(&adm, &symlink_adm).unwrap();
    fs::hard_link(&report, &hardlink_report).unwrap();
    for alias in [symlink_input, hardlink_input, symlink_adm, hardlink_report] {
        assert!(
            !command(
                "export-adm",
                &raw,
                &adm,
                &[
                    "--overwrite",
                    "--normalize-peak",
                    "-1",
                    "--positions",
                    alias.to_str().unwrap()
                ]
            )
            .status
            .success()
        );
        assert_eq!(fs::read(&raw).unwrap(), original);
        assert_eq!(fs::read(&adm).unwrap(), b"old-adm");
        assert_eq!(fs::read(&report).unwrap(), b"old-report");
    }
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 7);
}

#[test]
fn actual_case_insensitive_filesystems_reject_differently_spelled_output_alias() {
    let dir = Scratch::new();
    let probe = dir.0.join("CaseProbe");
    fs::write(&probe, b"probe").unwrap();
    if !dir.0.join("caseprobe").exists() {
        eprintln!("Skipping case-folded filesystem probe on this case-sensitive volume");
        // This host is case-sensitive. The publication-time collision unit
        // test still exercises the alias guard without a platform assumption.
        return;
    }
    fs::remove_file(probe).unwrap();
    let source = fixture("timestamps.ec3");
    let adm = dir.0.join("mix.wav");
    let alias = dir.0.join("MIX.WAV");
    let failure = command(
        "export-adm",
        &source,
        &adm,
        &[
            "--normalize-peak",
            "-1",
            "--overwrite",
            "--positions",
            alias.to_str().unwrap(),
        ],
    );
    assert!(!failure.status.success());
    assert!(!adm.exists() && !alias.exists() && !report(&adm).exists());
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 0);
}
