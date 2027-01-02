// pattern: Behavior Test

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicUsize, Ordering},
};

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        Self::new_in(&std::env::temp_dir(), &NEXT)
    }

    fn new_in(parent: &Path, next: &AtomicUsize) -> Self {
        loop {
            let id = next.fetch_add(1, Ordering::Relaxed);
            let root = parent.join(format!("openjoc-adm-positions-{}-{id}", std::process::id()));
            match fs::create_dir(&root) {
                Ok(()) => return Self(root),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => panic!("cannot create {}: {e}", root.display()),
            }
        }
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn parallel_scratch_skips_existing_directory_and_only_removes_its_own() {
    let parent = Scratch::new();
    let existing = Scratch::new_in(&parent.0, &AtomicUsize::new(0));
    let marker = existing.0.join("keep");
    fs::write(&marker, b"untouched").unwrap();

    // Restart the sequence to force a collision with an occupied directory.
    let next = AtomicUsize::new(0);
    let dirs = std::thread::scope(|s| {
        let threads: Vec<_> = (0..8)
            .map(|_| s.spawn(|| Scratch::new_in(&parent.0, &next)))
            .collect();
        threads
            .into_iter()
            .map(|t| t.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(fs::read_dir(&parent.0).unwrap().count(), dirs.len() + 1);
    drop(dirs);
    assert_eq!(fs::read_dir(&parent.0).unwrap().count(), 1);
    assert_eq!(fs::read(marker).unwrap(), b"untouched");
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

// Independent RIFF chunk walk: only compare the PCM payload, not container bytes.
fn riff_chunks(data: &[u8]) -> Vec<(&[u8], &[u8])> {
    assert_eq!(&data[..4], b"RIFF");
    assert_eq!(
        u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize + 8,
        data.len()
    );
    let mut chunks = vec![];
    let mut at = 12;
    while at < data.len() {
        let size = u32::from_le_bytes(data[at + 4..at + 8].try_into().unwrap()) as usize;
        chunks.push((&data[at..at + 4], &data[at + 8..at + 8 + size]));
        at += 8 + size + size % 2;
    }
    assert_eq!(at, data.len());
    chunks
}

#[test]
fn reconstruction_without_adm_matches_pcm_positions_and_programme_gain() {
    let dir = Scratch::new();
    let full = dir.0.join("full.wav");
    let wave = dir.0.join("rows.wav");
    let raw = dir.0.join("standalone");
    let side = dir.0.join("side");
    for (src, fmt) in [
        (fixture("timestamps.ec3"), "csv"),
        (fixture("adm-positions-sparse.ec3"), "jsonl"),
        (fixture("adm-positions-short-flat7x.ec3"), "jsonl"),
        (fixture("adm-positions-idx3.ec3"), "jsonl"),
    ] {
        let opts = ["--overwrite", "--normalize-peak=-1"];
        ok(&command("export-adm", &src, &full, &opts));
        ok(&command(
            "export-positions",
            &src,
            &raw,
            &["--overwrite", "--format", fmt],
        ));
        ok(&command(
            "export-reconstruction",
            &src,
            &wave,
            &[
                opts.as_slice(),
                &[
                    "--positions",
                    side.to_str().unwrap(),
                    "--positions-format",
                    fmt,
                ],
            ]
            .concat(),
        ));
        let expected = fs::read(&full).unwrap();
        let actual = fs::read(&wave).unwrap();
        let pcm = riff_chunks(&expected)
            .into_iter()
            .find(|(tag, _)| *tag == b"data")
            .unwrap()
            .1;
        let parts = riff_chunks(&actual);
        assert_eq!(
            parts.iter().map(|p| p.0).collect::<Vec<_>>(),
            [b"JUNK", b"fmt ", b"data"]
        );
        assert!(parts[2].1 == pcm);
        assert!(fs::read(&raw).unwrap() == fs::read(&side).unwrap());
        let read_json = |path: PathBuf| -> serde_json::Value {
            serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
        };
        let a = read_json(report(&full));
        let b = read_json(wave.with_extension("reconstruction-report.json"));
        assert_eq!(a["peak_attenuation"], b["peak_attenuation"]);
        assert_eq!(a["pcm_headroom_census"], b["pcm_headroom_census"]);
        assert_eq!(b["original_authored_identity_recovered"], false);
        let e = b["source_reconstruction_epochs"].as_array().unwrap();
        for pair in b["epoch_carrier_bindings"].as_array().unwrap() {
            let epoch = &e[usize::try_from(pair["epoch"].as_u64().unwrap()).unwrap()];
            assert_eq!(epoch["binding_state"], "carrier_local_rows");
            assert_eq!(
                pair["wave_channel"].as_u64().unwrap(),
                b["wave"]["reconstruction_channel_offset"].as_u64().unwrap()
                    + epoch["first_transport_row"].as_u64().unwrap()
                    + pair["local_row"].as_u64().unwrap()
            );
        }
        let bad = Command::new(env!("CARGO_BIN_EXE_openjoc"))
            .arg("validate-adm")
            .arg(&wave)
            .output()
            .unwrap();
        assert!(!bad.status.success());
    }
}

#[test]
fn pcm_bundle_fails_closed_on_truncation_clipping_and_destination_alias() {
    let dir = Scratch::new();
    let raw = dir.0.join("input.ec3");
    let out = dir.0.join("rows.wav");
    let side = dir.0.join("side");
    let rep = out.with_extension("reconstruction-report.json");
    for p in [&out, &side, &rep] {
        fs::write(p, b"keep").unwrap();
    }
    let orig = fs::read(fixture("timestamps.ec3")).unwrap();
    fs::write(&raw, &orig).unwrap();
    for (arg, path) in [
        ("--overwrite", side.as_path()),
        ("--normalize-peak=-1", side.as_path()),
        ("--overwrite", raw.as_path()),
        ("--overwrite", rep.as_path()),
    ] {
        let result = command(
            "export-reconstruction",
            &raw,
            &out,
            &[arg, "--positions", path.to_str().unwrap()],
        );
        assert!(!result.status.success());
        for p in [&out, &side, &rep] {
            assert_eq!(fs::read(p).unwrap(), b"keep");
        }
        assert_eq!(fs::read(&raw).unwrap(), orig);
    }
    fs::write(&raw, &orig[..orig.len() - 1]).unwrap();
    assert!(
        !command(
            "export-reconstruction",
            &raw,
            &out,
            &[
                "--overwrite",
                "--normalize-peak=-1",
                "--positions",
                side.to_str().unwrap()
            ]
        )
        .status
        .success()
    );
    for p in [&out, &side, &rep] {
        assert_eq!(fs::read(p).unwrap(), b"keep");
    }
    assert_eq!(fs::read_dir(dir.0.as_path()).unwrap().count(), 4);
}
