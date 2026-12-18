// pattern: Imperative Shell
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    time::{SystemTime, UNIX_EPOCH},
};

fn run(input: &Path, output: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_openjoc"))
        .arg("export-positions")
        .arg(input)
        .arg("-o")
        .arg(output)
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn cli_files_are_equivalent_and_failures_do_not_replace_existing_output() {
    let root = std::env::temp_dir().join(format!(
        "openjoc-positions-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&root).unwrap();
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/joc.ec3");
    let raw = root.join("source.ec3");
    fs::copy(source, &raw).unwrap();
    let json = root.join("events.jsonl");
    let csv = root.join("events.csv");
    for (out, args) in [(&json, &[][..]), (&csv, &["--format", "csv"][..])] {
        let result = run(&raw, out, args);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(result.stdout, [] as [u8; 0]);
    }
    let initial = fs::read_to_string(&json).unwrap();
    let csv = fs::read_to_string(&csv).unwrap();
    let mut lines = csv.lines();
    let header: Vec<_> = lines.next().unwrap().split(',').collect();
    assert_eq!(initial.lines().count(), 8);
    assert_eq!(lines.clone().count(), 8);
    for (json, row) in initial.lines().zip(lines) {
        let value: serde_json::Value = serde_json::from_str(json).unwrap();
        let cells = row.split(',').collect::<Vec<_>>();
        assert_eq!(cells.len(), header.len());
        assert_eq!(value.as_object().unwrap().len(), header.len());
        for (cell, key) in cells.into_iter().zip(&header) {
            let v = &value[*key];
            let expected = match v {
                serde_json::Value::Null => String::new(),
                serde_json::Value::String(s) => s.clone(),
                v => v.to_string(),
            };
            assert_eq!(cell, expected);
        }
    }
    assert!(!run(&raw, &json, &[]).status.success());
    assert!(run(&raw, &json, &["--overwrite"]).status.success());
    let original = fs::read(&raw).unwrap();
    assert!(!run(&raw, &raw, &["--overwrite"]).status.success());
    assert_eq!(fs::read(&raw).unwrap(), original);
    let mut truncated = original;
    truncated.pop();
    fs::write(&raw, truncated).unwrap();
    let bad = run(&raw, &json, &["--overwrite"]);
    assert!(!bad.status.success());
    assert_eq!(bad.stdout, [] as [u8; 0]);
    assert!(String::from_utf8_lossy(&bad.stderr).contains("after 7 complete AUs"));
    assert_eq!(fs::read_to_string(json).unwrap(), initial);
    assert_eq!(fs::read_dir(&root).unwrap().count(), 3);
    fs::remove_dir_all(root).unwrap();
}
