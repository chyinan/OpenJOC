# CLI reference

The original release audit for this page used the official OpenJOC v0.18.0
GNU/Linux x86_64 executable. The archive
`openjoc-0.18.0-x86_64-unknown-linux-gnu.tar.gz` has SHA-256
`a238d881b25b8b5723d1d1a257a64705165d2b9749cc95d98d7ae62fe26cf9d8`, matching
the release's `SHA256SUMS`; `openjoc --version` reported `OpenJOC 0.18.0`. No
local Cargo build was used for this audit. After extracting the bundle, these
commands were run from its root:

```sh
bin/openjoc --help
bin/openjoc inspect --help
bin/openjoc render-joc --help
bin/openjoc export-adm --help
```

That historical audit does not cover later source additions. The current
`--output-format f32|f64` syntax below was checked against locally built current-source
help; `--reference-f64` remains a compatibility alias. See
[the file-encoding contract](https://github.com/chyinan/OpenJOC/blob/047c99f24f27043531908bb1bb9f2e0e92d5cc8d/docs/JOC_RENDER.md#file-sample-encoding) for precision
and conflict behavior.

The CLI source in `crates/openjoc-cli/src/main.rs` remains the source of truth.
When syntax changes, re-run these help commands with the current CLI executable.

## Commands

```text
openjoc inspect <FILE> [--json] [--aus] [--objects] [--emdf] [--verbose] [--au-range START:END] [--trim-config-count N]
openjoc decode <FILE> -o <DIR> [--downmix <FILE> | --internal-base] [--streaming]
openjoc export-positions <INPUT.ec3> -o <FILE> [--format jsonl|csv] [--overwrite]
openjoc export-adm <INPUT|SCENE_DIR> -o <OUTPUT.wav|OUTPUT.bw64> [--adm-policy best-effort|strict] [--normalize-peak TARGET_DBFS] [--positions FILE [--positions-format jsonl|csv]] [--overwrite]
openjoc export-reconstruction <INPUT.ec3> -o <OUTPUT.wav> [--normalize-peak TARGET_DBFS] [--positions FILE [--positions-format jsonl|csv]] [--no-progress] [--overwrite]
openjoc validate-adm <FILE> [--json]
openjoc self-test [--fixture <JOC.ec3>]
openjoc diagnose-tools <FILE> --vector-id <ID> --json <OUTPUT>
openjoc census [MANIFEST] -o <DIR>
openjoc diagnose-oamd <FILE> [-o <DIR>] [--access-unit N | --au START..END | --all-access-units]
openjoc render-scene <SCENE> --binaural-sofa <FILE> --output <DIR> --backend direct|partitioned
openjoc render-joc <FILE> (--layout <PRESET> | --layout-file <CUSTOM.json>) --output <OUTPUT.wav|OUTPUT.caf>
openjoc decode-payload --downmix <FILE> --joc <FILE> --oamd <FILE> -o <DIR>
openjoc sofa inspect <FILE> [--json]
openjoc --version
```

## `inspect`

```text
usage: openjoc inspect <FILE> [--json] [--aus] [--objects] [--emdf] [--verbose] [--au-range START:END] [--trim-config-count N]
```

`inspect` reads raw EC-3 or a seekable ordinary MP4/M4A E-AC-3 track without writing audio. It reports the full stream census even when detail output is limited to selected access units.

- `--json` writes one schema-versioned JSON document to stdout. The JSON contract is version 1.
- `--aus` includes access-unit details.
- `--au-range START:END` selects an inclusive zero-based access-unit range and enables access-unit details. Selection does not reduce the full-stream census. The parser also accepts `--au N` as shorthand for `--au-range N:N`, although the v0.18.0 help synopsis lists only `--au-range`.
- `--objects` includes per-OAMD-slot activity and position statistics.
- `--emdf` expands human-readable EMDF configuration details. JSON always includes the EMDF census and configurations.
- `--verbose` adds component configuration and bounded diagnostic explanations.
- `--trim-config-count N` overrides the normative OAMD trim configuration count; the default is 9.

`inspect` exits zero when traversal completes, including when the report contains malformed metadata. Consumers should inspect `validation` and `diagnostics`, not only the exit code. A truncated or unreadable compressed stream emits its safely known partial report and exits nonzero.

## `export-positions`

```sh
openjoc export-positions input.ec3 -o positions.jsonl
openjoc export-positions input.ec3 -o positions.csv --format csv
```

This bounded metadata-only path reads a raw E-AC-3 stream, not a movie container, and does not synthesize PCM. JSON Lines is the default (`--format jsonl`); CSV contains a header and one row per update. Existing output requires `--overwrite`. Timestamps are source sample points, not a movie timeline; object indices are OAMD slots rather than authored ADM IDs. See the [stream inspector schema and event semantics](https://github.com/chyinan/OpenJOC/blob/master/docs/stream-inspector.md#streaming-object-positions).

## `render-joc`

```text
usage: openjoc render-joc <FILE> [--topology <TOPOLOGY.json>] (--layout <PRESET> | --layout-file <CUSTOM.json>) --output <OUTPUT.wav|OUTPUT.caf>
       [--downmix auto|loro|ltrt] (2.0 speaker output only; not binaural)
       [--dialnorm default|digital|analog] [--normalize-peak <TARGET_DBFS>]
       [--binaural [--binaural-hrtf <ID>] [--sofa <HRTF.sofa>] [--virtual-layout <LAYOUT>] | --binaural-sofa <HRTF.sofa>]
       [--backend direct|partitioned --partition-size N]
       [--lfe-policy exclude|equal-power-dual-mono]
       [--validation-profile auto|etsi-strict|observed-vendor-compat]
       [--trim-config-count N] [--internal-base-policy current-default|codec-core]
       [--drc disabled|line|rf|custom] [--drc-boost 0..=100 --drc-cut 0..=100]
       [--output-format f32|f64] [--diagnostic-contribution full|base-only|reconstruction-only]
       [--no-progress] [--performance-report <FILE.json>] [--overwrite]
```

Supported presets are `2.0`, `5.1`, `5.1.2`, `5.1.4`, `7.1`, `7.1.2`, `7.1.4`, `7.1.6`, `9.1`, `9.1.2`, `9.1.4`, `9.1.6`, and `22.2`. `--layout-file` accepts versioned custom spherical geometry; presets remain the ordinary path.

In binaural mode, `--binaural-hrtf` selects a built-in profile: `sadie-ii-d1-ku100` (the default) or `sadie-ii-d2-kemar`. See [Binaural and SOFA](../using/binaural-sofa.md) for complete commands.

`--drc` controls encoded E-AC-3 dynamic-range metadata. `--dialnorm` controls programme calibration. `--normalize-peak` applies one optional static file-output scalar after rendering. None of these options is a limiter or LUFS/true-peak normalizer.

## `export-reconstruction`

Exports raw E-AC-3 as a multichannel PCM24 WAVE, a same-stem `.reconstruction-report.json`, and optionally native position events. It does not create ADM XML and is not input for `validate-adm`. See [reconstruction export](../using/reconstructed-adm-export.md).

## `export-adm`

```text
usage: openjoc export-adm <INPUT|SCENE_DIR> -o <OUTPUT.wav|OUTPUT.bw64> [--adm-policy best-effort|strict] [--normalize-peak TARGET_DBFS] [--positions FILE [--positions-format jsonl|csv]] [--no-progress] [--overwrite]
```

The command exports a reconstructed RIFF/RF64 ADM BWF representation. It cannot recover the original ADM master. Best-effort is the default; strict rejects unsupported or unresolved dynamic binding.

For raw E-AC-3 only, add `--positions FILE` to write source OAMD events together with the ADM output and its report. Choose JSONL (default) or CSV using `--positions-format`. See [Reconstructed ADM export](../using/reconstructed-adm-export.md).

## Output and profile boundaries

- `ETSI_STRICT` is never auto-downgraded.
- `OBSERVED_VENDOR_COMPAT` is explicit and partial.
- Generic CLI streaming does not infer CMAF JOC from a container brand; the
  explicit CMAF adapter validates supplied `ec-3`/`dec3` metadata and complete
  fragmented samples before the common in-band classifier is called.
- `render-scene` accepts explicit static sources and the strict local SOFA subset only.
- ReconstructionBasis rows are not authored-object PCM.
- `--overwrite` is required for existing output files in non-interactive execution; replacements remain transactional. A directory at the audio or performance-report destination is always refused.
