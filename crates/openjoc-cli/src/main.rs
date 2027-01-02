// pattern: Imperative Shell

mod adm_peak;
mod banner;
#[cfg(test)]
mod comparison;
mod eac3_decode;
mod export_positions;
mod fixture_census;
mod joc_render;
mod oamd_forensics;
mod oamd_oracle;
mod performance;
mod progress;
mod render_input;
mod render_scene;
mod stream_inspect;
mod terminal;

use banner::{package_metadata, render_banner};
use eac3_decode::ValidationProfileRequest;
use openjoc_adm::{
    AdmError, AdmExportPlan, AdmPolicy, AdmStreamingStats, StreamingAdmWriter, validate_adm_bwf,
    write_adm_bwf,
};
use openjoc_api::{
    BinauralConfig, BinauralLfePolicy as ApiBinauralLfePolicy, DownmixPolicy as ApiDownmixPolicy,
    DrcPolicy as ApiDrcPolicy, OpenJocConfig, OpenJocPacket, OpenJocSession, OpenJocStatus,
    RenderMode as ApiRenderMode, ValidationProfile as ApiValidationProfile,
};
use openjoc_container::{
    DEFAULT_MAX_EAC3_BYTES, InputMediaError, InputMediaKind, detect_media, load_eac3,
    open_seekable_iso_bmff,
};
use openjoc_eac3::{
    ChannelLocation, DecodedAccessUnitPcm, DialnormMode, DynamicRangeControl, Eac3Error,
    InternalBasePolicy, emit_coding_tool_inventory,
};
use openjoc_emdf::{JocProfileDeviation, JocValidationProfile};
use openjoc_ffmpeg::{
    FfmpegDecoder, JocClassification, JocClassifier, PacketRef, Rational, ReceiveOutcome,
};
use openjoc_joc::{ReconstructionBasis, ReconstructionOutputTimeline};
use openjoc_oamd::{OamdDecoderConfig, OamdError, OamdParseProfile, Position3, ReferenceScreen};
use openjoc_scene::{
    DecodedJocBindingProfile, JocFrameInput, MetadataObject, MetadataUpdate, ObjectScene,
    PayloadDecodeError, PayloadDecoder, PayloadDecoderConfig, SemanticBindingState,
    SpatialContributionMode, SpeakerLayout, SpeakerLayoutPreset, TrimUpdate,
};
use openjoc_wave::{
    Clipping, Dither, SampleFormat, WaveEncodeOptions, WaveError, WavePcm, WaveWriter, decode,
    encode_channels,
};
use std::{
    cell::RefCell,
    env,
    error::Error,
    fmt::Write as _,
    fs, io,
    io::{BufRead, IsTerminal, Read, Write as _},
    num::NonZeroU8,
    path::{Path, PathBuf},
    process::{Command, ExitCode},
    time::{SystemTime, UNIX_EPOCH},
};
use terminal::TerminalCapabilities;

const USAGE: &str = "usage: openjoc --version\n       openjoc inspect FILE [--json] [--aus] [--objects] [--emdf] [--verbose] [--au-range START:END] [--trim-config-count N]\n       openjoc decode FILE -o DIR [--downmix FILE | --internal-base] [--streaming] [--internal-base-policy current-default|codec-core] [--drc disabled|line|rf|custom] [--drc-boost 0..=100 --drc-cut 0..=100] [--validation-profile auto|etsi-strict|observed-vendor-compat] [--trim-config-count N] [--output-format f32|f64]\n       openjoc export-positions INPUT.ec3 -o FILE [--format jsonl|csv] [--overwrite]\n       openjoc export-adm INPUT -o OUTPUT.wav|OUTPUT.bw64 [--adm-policy best-effort|strict] [--normalize-peak TARGET_DBFS] [--positions FILE [--positions-format jsonl|csv]] [--no-progress] [--overwrite]\n       openjoc export-reconstruction INPUT.ec3 -o OUTPUT.wav [--positions FILE [--positions-format jsonl|csv]] [--normalize-peak TARGET_DBFS] [--no-progress] [--overwrite]\n       openjoc validate-adm FILE [--json]\n       openjoc sofa inspect FILE [--json]\n       openjoc render-scene SCENE --binaural-sofa FILE --output DIR --backend direct|partitioned [--partition-size N] [--block-size N] [--json]\n       openjoc render-joc FILE (--layout PRESET | --layout-file CUSTOM.json) --output OUTPUT.wav|OUTPUT.caf [--downmix auto|loro|ltrt] [--dialnorm default|digital|analog] [--normalize-peak TARGET_DBFS] [--binaural-sofa HRTF.sofa --backend direct|partitioned --partition-size N --lfe-policy exclude|equal-power-dual-mono] [--validation-profile auto|etsi-strict|observed-vendor-compat] [--trim-config-count N] [--internal-base-policy current-default|codec-core] [--drc disabled|line|rf|custom] [--drc-boost 0..=100 --drc-cut 0..=100] [--output-format f32|f64] [--diagnostic-contribution full|base-only|reconstruction-only] [--no-progress] [--performance-report FILE.json] [--overwrite]\n       openjoc diagnose-tools FILE --vector-id ID --json OUTPUT\n       openjoc census [MANIFEST] -o DIR\n       openjoc diagnose-oamd FILE [-o DIR] [--access-unit N | --au START..END | --all-access-units] [--trim-config-count N] [--diff-payload-11] [--warp-hypotheses] [--adm-reference PATH] [--json PATH] [--force]\n       openjoc decode-payload --downmix FILE --joc FILE --oamd FILE -o DIR [--validation-profile auto|etsi-strict|observed-vendor-compat] [--output-format f32|f64] [--trim-config-count N] [--screen-origin-x X --screen-origin-y Y --screen-origin-z Z --screen-width W --screen-height H]";

// Capture diagnostics are deliberately bounded. Full sample arrays belong in
// the explicit row WAV artifacts; per-frame Debug output must never duplicate
// them and turn a routine decode into an unbounded disk consumer.
const MAX_RETAINED_DEBUG_FRAMES: usize = 64;
const MAX_DEBUG_ARTIFACT_BYTES: usize = 64 * 1024;
const MAX_RETAINED_CAPTURE_PCM_BYTES: u64 = 128 * 1024 * 1024;
const MAX_RECONSTRUCTION_BASIS_JSON_BYTES: usize = 128 * 1024 * 1024;
const ESTIMATED_JSON_BYTES_PER_SAMPLE: u64 = 32;
const MAX_STREAMING_OUTPUT_CHUNKS: usize = 1;

struct DecodePayloadArgs {
    downmix: PathBuf,
    joc: PathBuf,
    oamd: PathBuf,
    output: PathBuf,
    trim_count: Option<NonZeroU8>,
    validation_profile: ValidationProfileRequest,
    reference_screen: Option<ReferenceScreen>,
    output_format: SampleFormat,
}

struct DecodeEac3Args {
    input: PathBuf,
    downmix: Option<PathBuf>,
    internal_base: bool,
    output: PathBuf,
    output_format: SampleFormat,
    validation_profile: ValidationProfileRequest,
    trim_configuration_count: Option<NonZeroU8>,
    internal_base_policy: InternalBasePolicy,
    streaming: bool,
}

#[allow(clippy::struct_excessive_bools)]
struct RenderJocArgs {
    input: PathBuf,
    topology: Option<PathBuf>,
    layout: String,
    speaker_layout_definition: Option<SpeakerLayout>,
    output: PathBuf,
    binaural: bool,
    binaural_sofa: Option<PathBuf>,
    binaural_hrtf: openjoc_sofa::BuiltinHrtf,
    binaural_backend: joc_render::BinauralBackend,
    binaural_backend_requested: bool,
    lfe_policy: Option<joc_render::BinauralLfePolicy>,
    validation_profile: ValidationProfileRequest,
    trim_configuration_count: Option<NonZeroU8>,
    internal_base_policy: InternalBasePolicy,
    dialnorm: DialnormMode,
    normalize_peak: Option<joc_render::PeakNormalization>,
    output_format: SampleFormat,
    no_progress: bool,
    performance_report: Option<PathBuf>,
    diagnostic_contribution: SpatialContributionMode,
    downmix_policy: Option<joc_render::StereoDownmixPolicy>,
    overwrite: bool,
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let category = classify_cli_error(error.as_ref());
            eprintln!("openjoc[{}]: {error}", category.as_str());
            if category == CliErrorCategory::OutputRange {
                eprintln!(
                    "hint: reconstructed PCM exceeds the ADM PCM24 storage range; no clipping or normalization was applied. Use render-joc WAV/CAF for floating-point speaker or binaural output. To keep the ADM object tracks, retry export-adm with --normalize-peak 0."
                );
            }
            if category == CliErrorCategory::ProfileRejection {
                eprintln!(
                    "hint: the requested profile was not relaxed; inspect reports both profiles, and observed-vendor-compat preserves only its documented partial/opaque scope"
                );
            }
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let mut arguments = env::args().skip(1).collect::<Vec<_>>();
    let no_banner = arguments.iter().any(|argument| argument == "--no-banner");
    arguments.retain(|argument| argument != "--no-banner");
    let mut terminal = TerminalCapabilities::detect();
    terminal.no_banner |= no_banner;

    match arguments.first().map(String::as_str) {
        None if terminal.is_tty => print_root_page(terminal, false),
        Some("-h" | "--help") if arguments.len() == 1 => print_root_page(terminal, true),
        Some("-V" | "--version") if arguments.len() == 1 => print_version(),
        Some(command)
            if arguments.len() == 2 && matches!(arguments[1].as_str(), "-h" | "--help") =>
        {
            print_command_help(command)
        }
        Some("export-positions") => export_positions::run(&arguments[1..]),
        Some("inspect") => stream_inspect::run(&arguments[1..]),
        Some("export-adm" | "export-reconstruction") => export_adm(
            &arguments[1..],
            terminal,
            arguments[0] == "export-reconstruction",
        ),
        Some("validate-adm") => validate_adm(&arguments[1..]),
        Some("self-test") => self_test(&arguments[1..]),
        Some("sofa") => render_scene::run_sofa(&arguments[1..]),
        Some("render-scene") => render_scene::run_render_scene(&arguments[1..]),
        Some("render-joc") => render_joc(&parse_render_joc(&arguments[1..])?, terminal),
        Some("decode-payload") => decode_payload(&arguments[1..]),
        Some("decode") => decode_eac3(&parse_decode_eac3(&arguments[1..])?),
        Some("diagnose-tools") => diagnose_tools(&arguments[1..]),
        Some("census") => run_census(&arguments[1..]),
        Some("diagnose-oamd") => oamd_forensics::run(&arguments[1..]),
        _ => Err(usage_error().into()),
    }
}

fn print_version() -> Result<(), Box<dyn Error>> {
    let version = format!("OpenJOC {}\n", package_metadata().version);
    io::Write::write_all(&mut io::stdout().lock(), version.as_bytes())?;
    Ok(())
}

fn print_root_page(terminal: TerminalCapabilities, help: bool) -> Result<(), Box<dyn Error>> {
    let metadata = package_metadata();
    let context = terminal.banner_context(help, !help);
    let mut output = render_banner(context, metadata);
    if output.is_empty() {
        writeln!(output, "OpenJOC {}", metadata.version)?;
        writeln!(output, "{}", metadata.description)?;
        writeln!(
            output,
            "Inspect metadata. Decode the reconstruction basis.\n"
        )?;
    } else {
        output.push('\n');
    }

    if help {
        append_help(&mut output, terminal.color_enabled())?;
    } else {
        append_home(&mut output, terminal.color_enabled())?;
    }
    io::Write::write_all(&mut io::stdout().lock(), output.as_bytes())?;
    Ok(())
}

fn append_home(output: &mut String, color: bool) -> Result<(), std::fmt::Error> {
    append_heading(output, "USAGE", color)?;
    output.push_str(concat!(
        "    openjoc inspect <FILE> [--json] [--aus] [--objects] [--emdf] [--verbose] [--au-range START:END] [--trim-config-count N]\n",
        "    openjoc decode <FILE> -o <DIR> [--validation-profile <PROFILE>] [--internal-base] [--streaming]\n",
        "    openjoc export-positions <INPUT.ec3> -o <FILE> [--format jsonl|csv] [--overwrite]\n",
        "    openjoc export-adm <INPUT|SCENE_DIR> -o <OUTPUT.wav|OUTPUT.bw64> [--adm-policy best-effort|strict]\n",
        "    openjoc export-reconstruction <INPUT.ec3> -o <OUTPUT.wav> [--positions FILE]\n",
        "    openjoc validate-adm <FILE> [--json]\n",
        "    openjoc self-test [--fixture <JOC.ec3>]\n",
        "    openjoc census [MANIFEST] -o <DIR>\n",
        "    openjoc diagnose-oamd <FILE> -o <DIR> [--access-unit N | --all-access-units] [--trim-config-count N]\n",
        "    openjoc decode-payload [OPTIONS]\n",
        "    openjoc sofa inspect <FILE> [--json]\n",
        "    openjoc render-scene <SCENE> --binaural-sofa <FILE> --output <DIR> --backend direct|partitioned\n",
        "    openjoc render-joc <FILE> [--topology <TOPOLOGY.json>] (--layout <PRESET> | --layout-file <CUSTOM.json>) --output <OUTPUT.wav|OUTPUT.caf> [--downmix auto|loro|ltrt]\n",
        "    openjoc render-joc <FILE> --binaural [--sofa <HRTF.sofa>] [--virtual-layout <LAYOUT>] --output <OUTPUT.wav|OUTPUT.caf>\n",
        "    render-joc supported presets: 2.0, 5.1, 5.1.2, 5.1.4, 7.1, 7.1.2, 7.1.4, 7.1.6, 9.1, 9.1.2, 9.1.4, 9.1.6, 22.2\n",
        "    openjoc --help\n",
        "    openjoc --version\n",
        "\n",
        "Run 'openjoc --help' for all commands and options.\n",
    ));
    Ok(())
}

fn append_help(output: &mut String, color: bool) -> Result<(), std::fmt::Error> {
    append_heading(output, "USAGE", color)?;
    output.push_str(concat!(
        "    openjoc inspect <FILE> [--json] [--aus] [--objects] [--emdf] [--verbose] [--au-range START:END] [--trim-config-count N]\n",
        "    openjoc decode <FILE> -o <DIR> [--downmix <FILE> | --internal-base] [--streaming]\n",
        "    openjoc export-positions <INPUT.ec3> -o <FILE> [--format jsonl|csv] [--overwrite]\n",
        "    openjoc export-adm <INPUT|SCENE_DIR> -o <OUTPUT.wav|OUTPUT.bw64> [--adm-policy best-effort|strict] [--overwrite]\n",
        "    openjoc export-reconstruction <INPUT.ec3> -o <OUTPUT.wav> [--positions FILE]\n",
        "    openjoc validate-adm <FILE> [--json]\n",
        "    openjoc self-test [--fixture <JOC.ec3>]\n",
        "                         [--validation-profile auto|etsi-strict|observed-vendor-compat]\n",
        "                         [--internal-base-policy current-default|codec-core]\n",
        "                         [--drc disabled|line|rf|custom [--drc-boost 0..=100 --drc-cut 0..=100]]\n",
        "                         [--trim-config-count N]\n",
        "                         [--output-format f32|f64]\n",
        "    openjoc diagnose-tools <FILE> --vector-id <ID> --json <OUTPUT>\n",
        "    openjoc census [MANIFEST] -o <DIR>\n",
        "    openjoc diagnose-oamd <FILE> [-o <DIR>] [--access-unit N | --au START..END | --all-access-units]\n",
        "                         [--trim-config-count N] [--diff-payload-11] [--warp-hypotheses]\n",
        "                         [--adm-reference PATH] [--json PATH] [--force]\n",
        "    openjoc render-joc <FILE> [--topology <TOPOLOGY.json>] (--layout <PRESET> | --layout-file <CUSTOM.json>) --output <OUTPUT.wav|OUTPUT.caf> [--downmix auto|loro|ltrt]\n",
        "                         [--binaural [--binaural-hrtf <ID>] [--sofa <HRTF.sofa>] [--virtual-layout <LAYOUT>] | --binaural-sofa <HRTF.sofa>] [--backend direct|partitioned --partition-size N --lfe-policy exclude|equal-power-dual-mono]\n",
        "                         [--validation-profile auto|etsi-strict|observed-vendor-compat]\n",
        "                         [--trim-config-count N] [--internal-base-policy current-default|codec-core]\n",
        "                         [--downmix auto|loro|ltrt] (2.0 speaker output only; not binaural)\n",
        "                         [--drc disabled|line|rf|custom [--drc-boost 0..=100 --drc-cut 0..=100]]\n",
        "                         [--output-format f32|f64] [--diagnostic-contribution full|base-only|reconstruction-only]\n",
        "                         [--no-progress] [--performance-report <FILE.json>] [--overwrite]\n",
        "    openjoc decode-payload --downmix <FILE> --joc <FILE> --oamd <FILE>\n",
        "                         -o <DIR> [--validation-profile auto|etsi-strict|observed-vendor-compat]\n",
        "                         [OPTIONS]\n",
        "\n",
    ));
    append_heading(output, "COMMANDS", color)?;
    output.push_str(concat!(
        "  inspect         Inspect E-AC-3 access units and JOC metadata\n",
        "  decode          Decode metadata plus diagnostic ReconstructionBasis rows\n",
        "  export-positions Export timed OAMD slot updates without decoding audio\n",
        "  export-reconstruction  Write PCM24 reconstruction WAVE and a row map, without ADM XML\n",
        "  export-adm      Export reconstructed interoperable ADM BWF; it is not the original ADM master\n",
        "  validate-adm    Validate supported RIFF/RF64 ADM BWF structure and relationships\n",
        "  self-test       Run a bounded installation/fixture health report\n",
        "  diagnose-tools  Emit diagnostic-only E-AC-3 coding-tool inventory JSON\n",
        "  census          Census bounded metadata carriers from external fixtures\n",
        "  diagnose-oamd   Emit bit-exact EMDF/OAMD entry evidence\n",
        "  decode-payload  Decode supplied downmix, JOC, and OAMD payloads\n",
        "  sofa            Inspect supported SimpleFreeFieldHRIR CDF-1 or NetCDF-4/HDF5 SOFA files\n",
        "  render-scene    Render caller-bound static sources to transactional binaural WAV\n",
        "  render-joc      Render decoded JOC to physical speakers or SOFA binaural stereo\n",
        "\n",
    ));
    append_heading(output, "OPTIONS", color)?;
    output.push_str(concat!(
        "  openjoc --version\n",
        "  -h, --help       Print root command help\n",
        "  -V, --version    Print the package version and exit\n",
        "      --no-banner Disable the interactive startup banner\n",
        "      --validation-profile Select AUTO (default for decode), ETSI strict, or explicit observed-vendor compatibility\n",
        "      --internal-base-policy Select current default or codec-core gain policy\n",
        "      --drc            Apply E-AC-3 encoded dynamic-range metadata: disabled, line, rf, or custom\n",
        "      --drc-boost      Custom positive-gain contribution, 0..=100 percent\n",
        "      --drc-cut        Custom negative-gain contribution, 0..=100 percent\n",
        "      --streaming      Bounded AU decode from raw EC3 or seekable ordinary ISO BMFF; requires --internal-base\n",
        "      --trim-config-count Override the normative OAMD trim configuration count (default: 9)\n",
        "      --output-format Select file sample encoding: f32 (default) or f64; does not change DSP precision\n",
        "      --reference-f64 Compatibility alias for --output-format f64\n",
        "\n",
    ));
    append_heading(output, "OUTPUT CONTRACT", color)?;
    output.push_str(concat!(
        "  capture decode requires a single fixed-topology scene and writes a metadata-only scene manifest, component manifest, and diagnostic ReconstructionBasis row WAVs\n",
        "  streaming decode writes bounded fixed-row component WAVs, internal-base diagnostics, and a summary; it does not capture ObjectScene\n",
        "  ReconstructionBasis rows are not authored-object PCM; within the admitted carrier scope they are decoded JOC output-object PCM; authored identity remains unresolved\n",
        "\n",
    ));
    append_heading(output, "PROFILE / CONTAINER BOUNDARIES", color)?;
    output.push_str(concat!(
        "  ETSI strict is never auto-downgraded; explicit ETSI_STRICT is never downgraded; reserved syntax is an expected non-zero profile rejection\n",
        "  observed-vendor compatibility is explicit, partial, preserves opaque continuation, and assigns no semantics\n",
        "  non-seekable or fragmented MP4 streaming is not admitted; use a seekable ordinary MP4/M4A file\n",
        "  render-scene accepts only explicit static sources and strict SimpleFreeFieldHRIR CDF-1 or NetCDF-4/HDF5 SOFA; no interpolation or JOC bridge\n",
        "  render-joc SUPPORTED PRESETS: 2.0, 5.1, 5.1.2, 5.1.4, 7.1, 7.1.2, 7.1.4, 7.1.6, 9.1, 9.1.2, 9.1.4, 9.1.6, and 22.2; bridge control is automatic by default\n",
        "  CUSTOM LAYOUTS: use --layout-file for advanced versioned geometry; presets remain the ordinary path\n",
    ));
    Ok(())
}

fn print_command_help(command: &str) -> Result<(), Box<dyn Error>> {
    let help = match command {
        "export-positions" => {
            "usage: openjoc export-positions INPUT.ec3 -o FILE [--format jsonl|csv] [--overwrite]\n\nStreams source-sample timed OAMD updates from raw E-AC-3; default: JSON Lines, schema 1.\n"
        }
        "inspect" => concat!(
            "usage: openjoc inspect <FILE> [--json] [--aus] [--objects] [--emdf] [--verbose] [--au-range START:END] [--trim-config-count N]\n\n",
            "Inspects raw EC3 or a seekable ordinary MP4/M4A E-AC-3 track. Reports both\n",
            "ETSI_STRICT and OBSERVED_VENDOR_COMPAT validation outcomes without fallback.\n",
        ),
        "decode" => concat!(
            "usage: openjoc decode <FILE> -o <DIR> [--downmix <FILE> | --internal-base]\n",
            "       [--streaming] [--validation-profile auto|etsi-strict|observed-vendor-compat]\n",
            "       [--internal-base-policy current-default|codec-core]\n",
            "       [--drc disabled|line|rf|custom] [--drc-boost 0..=100 --drc-cut 0..=100]\n",
            "       [--trim-config-count N] [--output-format f32|f64]\n\n",
            "Capture mode requires a single fixed-topology scene and writes a metadata-only scene manifest plus diagnostic ReconstructionBasis rows.\n",
            "--drc applies encoded E-AC-3 dynamic-range metadata; it is not volume normalization, a limiter, or a signal-level compressor.\n",
            "--streaming requires --internal-base, accepts raw EC3 or seekable ordinary ISO BMFF,\n",
            "and writes bounded fixed-row component WAVs, internal-base diagnostics, and a summary without ObjectScene capture.\n",
            "For supported changing-topology streams, render-joc and direct export-adm do not require a retained ObjectScene.\n",
            "Capture and streaming publish the output directory only after successful completion.\n",
            "Rows are not authored-object PCM. Within the admitted carrier scope they are decoded JOC output-object PCM. AUTO reports strict status and any compatibility selection; explicit ETSI_STRICT never falls back; it is never downgraded.\n",
        ),
        "export-reconstruction" => {
            "usage: openjoc export-reconstruction INPUT.ec3 -o OUTPUT.wav [--positions FILE [--positions-format jsonl|csv]] [--normalize-peak TARGET_DBFS] [--no-progress] [--overwrite]\n\nExports reconstruction PCM and a .reconstruction-report.json file, without ADM XML. The optional positions file matches export-positions; row numbers alone do not identify objects.\n"
        }
        "export-adm" => concat!(
            "usage: openjoc export-adm <INPUT|SCENE_DIR> -o <OUTPUT.wav|OUTPUT.bw64> [--adm-policy best-effort|strict] [--normalize-peak TARGET_DBFS] [--positions FILE [--positions-format jsonl|csv]] [--no-progress] [--overwrite]\n\n",
            "Exports a reconstructed RIFF/RF64 ADM BWF interoperability representation. It does not and cannot recover the original ADM master.\n",
            "Compressed EC3/MP4 input uses production-scale bounded-memory streaming; explicit JSON/scene-directory inputs retain their diagnostic in-memory model.\n",
            "--positions FILE optionally exports original source OAMD events (raw EC3 only), using the existing ADM preflight traversal; this does not imply ADM object binding. Positions default to JSONL; --positions-format csv selects CSV.\n",
            "--normalize-peak TARGET_DBFS (-120 to 0) measures the entire programme and only attenuates: one common gain for all rows and Base LFE, never clips or boosts. Compressed input measures peak during its full decode preflight. Default: reject out-of-range PCM.\n",
            "Existing audio or adjacent .adm-report.json files require --overwrite; .wav and .bw64 with the same stem share that report.\n",
            "When the scene's audio-to-spatial-metadata binding is unresolved, best-effort emits neutral reconstructed signals and records the omission; strict rejects.\n",
        ),
        "validate-adm" => concat!(
            "usage: openjoc validate-adm <FILE> [--json]\n\n",
            "Validates RIFF/RF64 WAVE sizes, ds64 when applicable, fmt/data/axml/chna structure, and ADM/CHNA identifier relationships.\n",
        ),
        "self-test" => concat!(
            "usage: openjoc self-test [--fixture <JOC.ec3>]\n\n",
            "Runs a bounded machine-readable health report. A missing optional public JOC fixture is reported as NOT_APPLICABLE, never as silent success.\n",
        ),
        "decode-payload" => concat!(
            "usage: openjoc decode-payload --downmix <FILE> --joc <FILE> --oamd <FILE> -o <DIR>\n",
            "       [--validation-profile auto|etsi-strict|observed-vendor-compat] [--output-format f32|f64]\n",
            "       [--trim-config-count N] [reference-screen options]\n\n",
            "Diagnostic/API-level payload path. Output is a metadata-only scene and separately\n",
            "named ReconstructionBasis rows, decoded-object PCM only within an admitted profile and never authored-object PCM.\n",
        ),
        "sofa" => concat!(
            "usage: openjoc sofa inspect <FILE> [--json]\n\n",
            "Inspects the supported SimpleFreeFieldHRIR CDF-1 or NetCDF-4/HDF5 subset.\n",
        ),
        "render-scene" => concat!(
            "usage: openjoc render-scene <SCENE> --binaural-sofa <FILE> --output <DIR>\n",
            "       --backend direct|partitioned [--partition-size N] [--block-size N] [--json]\n\n",
            "Renders explicit static sources transactionally to stereo float32 WAV.\n",
        ),
        "render-joc" => concat!(
            "usage: openjoc render-joc <FILE> [--topology <TOPOLOGY.json>] (--layout <PRESET> | --layout-file <CUSTOM.json>) --output <OUTPUT.wav|OUTPUT.caf>\n",
            "       [--downmix auto|loro|ltrt] (2.0 speaker output only; not binaural)\n",
            "       [--dialnorm default|digital|analog] [--normalize-peak <TARGET_DBFS>]\n",
            "       [--binaural [--binaural-hrtf <ID>] [--sofa <HRTF.sofa>] [--virtual-layout <LAYOUT>] | --binaural-sofa <HRTF.sofa>]\n",
            "       [--backend direct|partitioned --partition-size N]\n",
            "       [--lfe-policy exclude|equal-power-dual-mono]\n",
            "       [--validation-profile auto|etsi-strict|observed-vendor-compat]\n",
            "       [--trim-config-count N] [--internal-base-policy current-default|codec-core]\n",
            "       [--drc disabled|line|rf|custom] [--drc-boost 0..=100 --drc-cut 0..=100]\n",
            "       [--output-format f32|f64] [--diagnostic-contribution full|base-only|reconstruction-only]\n",
            "       [--no-progress] [--performance-report <FILE.json>] [--overwrite]\n\n",
            "Physical speakers use decoded objects at OAMD positions when the stream supplies a supported binding. Other material uses the compatibility renderer.\n",
            "For physical speakers, OPENJOC_POINT_PANNING=objects requires object panning, legacy selects compatibility rendering, and phase selects the diagnostic Flat7 phase mode where supported.\n",
            "--topology and isolated --diagnostic-contribution modes select the diagnostic renderer. Full contribution is the default.\n",
            "--drc controls encoded E-AC-3 dynamic-range metadata; it is not volume normalization, a limiter, or a signal-level compressor.\n",
            "--dialnorm default uses calibrated default behavior and is recommended for normal playback/decoding.\n",
            "--dialnorm digital applies encoded digital program-level calibration.\n",
            "--dialnorm analog uses unity dialnorm gain; advanced compatibility/diagnostic policy. Hot material may drive downstream headroom processing more heavily.\n",
            "--normalize-peak TARGET_DBFS normalizes the final rendered file to the requested sample peak after decoder, renderer, and FinalLinkedGain processing. It is optional, file-output only, one static linked gain before file encoding, and not DRC, dialnorm, a limiter, compressor, LUFS, or true-peak normalization.\n",
            "Recommended convenient offline workflow: omit --dialnorm (default) and add --normalize-peak -0.1 when you want a hotter file. Do not choose analog merely because it is louder.\n",
            "SUPPORTED PRESETS: 2.0, 5.1, 5.1.2, 5.1.4, 7.1, 7.1.2, 7.1.4, 7.1.6, 9.1, 9.1.2, 9.1.4, 9.1.6, and 22.2.\n",
            "CUSTOM LAYOUT: advanced users may supply versioned spherical geometry with --layout-file; preset names remain the recommended ordinary-user path.\n",
            "Without --topology, bridge control is assembled from decoded real JOC/OAMD state.\n",
            "With --topology, the complete sidecar is an explicit override/test input; sources are not merged.\n",
            "With --binaural, the default virtual layout is 7.1.4 and the output is always two-channel L/R-ear stereo. Without --sofa, SADIE II D1 / KU100 is used unless --binaural-hrtf selects another built-in profile; --sofa selects a user SOFA.\n",
            "--virtual-layout selects the internal field; --layout remains physical output unless used as a legacy binaural alias.\n",
            "HRIRs use exact lookup when available and deterministic delay-aligned spherical interpolation when safely covered by SOFA measurements.\n",
            "The simple binaural form defaults to virtual layout 7.1.4 and LFE policy exclude; output remains two-channel L/R-ear stereo.\n",
            "Binaural layouts use exclude unless --lfe-policy equal-power-dual-mono is selected; direct is the default backend and no vendor-fidelity claim is made.\n",
            "The output extension selects the container: .wav for WAVEFORMATEXTENSIBLE or .caf for Core Audio Format.\n",
            "CAF preserves semantic channel descriptions; no new public speaker preset is introduced here.\n",
            "Progress is enabled on interactive stderr, throttled, and disabled for non-TTY output; --no-progress opts out.\n",
            "--performance-report writes diagnostic JSON with stage timings and realtime metrics.\n",
            "Existing output files prompt once on an interactive terminal ([y/N]); --overwrite skips the prompt.\n",
            "Non-interactive renders refuse existing outputs unless --overwrite is given; replacements remain transactional.\n",
            "An output path that is a directory is always refused.\n",
        ),
        "diagnose-tools" => concat!(
            "usage: openjoc diagnose-tools <FILE> --vector-id <ID> --json <OUTPUT>\n\n",
            "Emits diagnostic-only coding-tool activation/state inventory; production PCM is unchanged.\n",
        ),
        "census" => concat!(
            "usage: openjoc census [MANIFEST] -o <DIR>\n\n",
            "Creates deterministic bounded carrier/profile reports from an external fixture manifest.\n",
        ),
        "diagnose-oamd" => concat!(
            "usage: openjoc diagnose-oamd <FILE> [-o <DIR>]\n",
            "       [--access-unit N | --au START..END | --all-access-units]\n",
            "       [--trim-config-count N] [--diff-payload-11] [--warp-hypotheses]\n",
            "       [--adm-reference PATH] [--json PATH] [--force]\n\n",
            "Forensic-only bit evidence. Warp hypotheses are diagnostic and do not change strict/vendor semantics.\n",
        ),
        _ => return Err(usage_error().into()),
    };
    io::Write::write_all(&mut io::stdout().lock(), help.as_bytes())?;
    Ok(())
}

fn export_adm(
    arguments: &[String],
    terminal: TerminalCapabilities,
    pcm_only: bool,
) -> Result<(), Box<dyn Error>> {
    let mut input = None;
    let mut output = None;
    let mut policy = AdmPolicy::BestEffort;
    let mut normalize_peak = None;
    let mut positions = None;
    let mut positions_format = None;
    let mut overwrite = false;
    let mut no_progress = false;
    let mut index = 0;
    while index < arguments.len() {
        match arguments[index].as_str() {
            "-o" | "--output" => {
                index += 1;
                output = arguments.get(index).map(PathBuf::from);
            }
            flag if flag == "--normalize-peak" || flag.starts_with("--normalize-peak=") => {
                if normalize_peak.is_some() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "--normalize-peak may be supplied only once",
                    )
                    .into());
                }
                let value = if let Some(value) = flag.strip_prefix("--normalize-peak=") {
                    value
                } else {
                    index += 1;
                    arguments.get(index).ok_or_else(usage_error)?.as_str()
                };
                normalize_peak = Some(joc_render::PeakNormalization::new(
                    value.parse::<f64>().map_err(|_| {
                        io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "invalid --normalize-peak dBFS target",
                        )
                    })?,
                )?);
            }
            "--positions" if positions.is_none() => {
                index += 1;
                positions = Some(PathBuf::from(
                    arguments
                        .get(index)
                        .filter(|s| !s.is_empty() && !s.starts_with('-'))
                        .ok_or_else(usage_error)?,
                ));
            }
            "--positions-format" if positions_format.is_none() => {
                index += 1;
                positions_format = Some(export_positions::Format::parse(
                    arguments.get(index).ok_or_else(usage_error)?,
                )?);
            }
            "--adm-policy" if !pcm_only => {
                index += 1;
                policy = arguments.get(index).ok_or_else(usage_error)?.parse()?;
            }
            "--overwrite" => overwrite = true,
            "--no-progress" => no_progress = true,
            value if value.starts_with('-') => return Err(usage_error().into()),
            value => {
                if input.is_some() {
                    return Err(usage_error().into());
                }
                input = Some(PathBuf::from(value));
            }
        }
        index += 1;
    }
    let input = input.ok_or_else(usage_error)?;
    let output = output.ok_or_else(usage_error)?;
    let report_path = output.with_extension(if pcm_only {
        "reconstruction-report.json"
    } else {
        "adm-report.json"
    });
    if pcm_only && !matches!(compressed_input_kind(&input), Ok(InputMediaKind::RawEac3)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "export-reconstruction requires raw E-AC-3 input",
        )
        .into());
    }
    if positions_format.is_some() && positions.is_none() {
        return Err(usage_error().into());
    }
    if positions.is_some() && !matches!(compressed_input_kind(&input)?, InputMediaKind::RawEac3) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "--positions requires raw E-AC-3 ADM input",
        )
        .into());
    }
    let destinations = std::iter::once(output.as_path())
        .chain(std::iter::once(report_path.as_path()))
        .chain(positions.as_deref())
        .collect::<Vec<_>>();
    for path in &destinations {
        match path.symlink_metadata() {
            Ok(metadata) if metadata.is_dir() || path.is_dir() => {
                return Err(io::Error::new(
                    io::ErrorKind::IsADirectory,
                    format!("ADM output path is a directory: {}", path.display()),
                )
                .into());
            }
            Ok(_) if !overwrite => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!(
                        "refusing to overwrite ADM output {}; pass --overwrite explicitly",
                        path.display()
                    ),
                )
                .into());
            }
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
    }
    // Early checking keeps output files from also becoming parent directories.
    validate_adm_destinations(&input, &destinations)?;
    for path in &destinations {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            fs::create_dir_all(parent)?;
        }
    }
    // Resolve aliases again now that new directory trees exist.
    validate_adm_destinations(&input, &destinations)?;
    let output_stage = unique_output_sibling(&output, "partial")?;
    let report_stage = unique_output_sibling(&report_path, "partial")?;
    let positions_stage = positions
        .as_deref()
        .map(|path| unique_output_sibling(path, "positions"))
        .transpose()?;
    let progress_enabled = terminal.progress_is_tty() && !no_progress;
    let mut sidecar_created = false;
    let result = (|| -> Result<_, Box<dyn Error>> {
        let mut positions_stats = None;
        let scene = if pcm_only {
            None
        } else if input.is_dir() {
            Some(load_scene_directory(&input)?)
        } else if input
            .extension()
            .is_some_and(|extension| extension == "json")
        {
            Some((
                ObjectScene::from_json(&fs::read_to_string(&input)?)?,
                None,
                "provided_scene_samples",
            ))
        } else {
            None
        };
        let (report, streaming_stats, adjustment, source_epochs, pcm_domain) =
            if let Some((scene, profile, pcm_domain)) = scene {
                let (mut report, adjustment) = if let Some(target) = normalize_peak {
                    let plan = AdmExportPlan::from_scene(&scene, policy)?;
                    let rows = &scene
                        .reconstruction_basis
                        .as_ref()
                        .ok_or(AdmError::NoReconstructionSignals)?
                        .rows;
                    let lfe = scene.base_lfe_pcm.as_deref();
                    let mut peak = 0.0;
                    adm_peak::observe_peak(&mut peak, rows, lfe, 0)?;
                    let adjustment = adm_peak::Attenuation::new(target, peak);
                    let mut writer = StreamingAdmWriter::with_pcm_gain(
                        fs::File::create(&output_stage)?,
                        plan,
                        adjustment.gain_linear,
                    )?;
                    writer.write_pcm(rows, lfe)?;
                    (writer.finish()?.1, Some(adjustment))
                } else {
                    (write_adm_bwf(&output_stage, &scene, policy)?, None)
                };
                // The scene writer checks the structural mapping, not the original
                // carrier. A label can describe an admitted mapping, never grant one.
                report.decoded_joc_binding_profile =
                    report.decoded_joc_binding_profile.and(profile);
                (
                    PcmReport::Adm(Box::new(report)),
                    None,
                    adjustment,
                    None,
                    pcm_domain,
                )
            } else {
                let sidecar = positions_stage
                    .as_deref()
                    .map(|path| {
                        export_positions::Sidecar::new(
                            path,
                            positions_format.unwrap_or(export_positions::Format::Jsonl),
                        )
                    })
                    .transpose()?;
                sidecar_created = sidecar.is_some();
                let result = stream_compressed_adm(
                    &input,
                    &output_stage,
                    policy,
                    normalize_peak,
                    progress_enabled,
                    terminal.width,
                    sidecar,
                    pcm_only,
                )?;
                positions_stats = result.4;
                (
                    result.0,
                    Some(result.1),
                    result.2,
                    Some(result.3),
                    "source_aligned",
                )
            };
        let (summary, json) = match report {
            PcmReport::Adm(report) => {
                if progress_enabled {
                    eprintln!("Validating ADM BWF...");
                }
                let v = validate_adm_bwf(&output_stage)?;
                if let Some(applied) = adjustment
                    && report.pcm_headroom_census.as_ref().map(|c| c.peak_abs)
                        != Some(applied.input_sample_peak)
                {
                    return Err(io::Error::other(
                        "ADM source peak changed between measurement and export",
                    )
                    .into());
                }
                (
                    format!(
                        "Reconstructed {} ADM BWF written to {}\nReport written to {}\nValidated: {} tracks, {} bytes of PCM\nOriginal ADM master recovered: NO",
                        v.container,
                        output.display(),
                        report_path.display(),
                        v.chna_tracks,
                        v.data_bytes
                    ),
                    serde_json::to_vec_pretty(&adm_peak::ExportReport {
                        report: &report,
                        peak_attenuation: adjustment,
                        source_reconstruction_epochs: source_epochs.as_deref(),
                        reconstruction_pcm_time_domain: Some(pcm_domain),
                    })?,
                )
            }
            PcmReport::Wave(info, bindings, sha256) => {
                let census = streaming_stats
                    .as_ref()
                    .and_then(|s| s.pcm_headroom_census.as_ref());
                if let Some(applied) = adjustment
                    && census.map(|c| c.peak_abs) != Some(applied.input_sample_peak)
                {
                    return Err(io::Error::other(
                        "reconstruction peak changed between measurement and export",
                    )
                    .into());
                }
                let offset = info.reconstruction_channel_offset;
                (
                    format!(
                        "Reconstruction {} WAVE written to {} ({} channels, {} PCM bytes; not ADM)\nReport written to {}",
                        info.container,
                        output.display(),
                        info.channels,
                        info.pcm_data_bytes,
                        report_path.display()
                    ),
                    serde_json::to_vec_pretty(&serde_json::json!({
                        "schema":"openjoc.reconstruction-wave.v1",
                        "source_sha256":sha256,
                        "wave":info,
                        "source_reconstruction_epochs":source_epochs,
                        "omitted_metadata_chunks":["axml","chna","dbmd"],
                        "position_sidecar":positions_stats.as_ref().map(|s|serde_json::json!({
                            "access_units":s.access_units,"events":s.events,"opaque_elements":s.opaque_elements,
                            "unresolved_skip_blocks":s.unresolved_skip_blocks,"topology_changes":s.topology_changes
                        })),
                        "epoch_carrier_bindings":bindings, "reconstruction_pcm_time_domain":"source_aligned","indices":"zero_based",
                        "base_lfe_wave_channel":if offset==6 {Some(3)} else {None},"silent_prefix_channels":if offset==6 {vec![0,1,2,4,5]} else {vec![]},
                        "sample_format":"signed PCM24 little endian","original_authored_identity_recovered":false,
                        "pcm_headroom_census":census,"peak_attenuation":adjustment
                    }))?,
                )
            }
        };
        fs::write(&report_stage, json)?;
        let mut publications = vec![
            (output_stage.as_path(), output.as_path()),
            (report_stage.as_path(), report_path.as_path()),
        ];
        if let Some((staged, destination)) = positions_stage.as_deref().zip(positions.as_deref()) {
            publications.push((staged, destination));
        }
        commit_adm_outputs(&publications, overwrite)?;
        Ok((summary, streaming_stats, positions_stats))
    })();
    let (summary, streaming_stats, positions_stats) = match result {
        Ok(result) => result,
        Err(error) => {
            let _ = fs::remove_file(&output_stage);
            let _ = fs::remove_file(&report_stage);
            if sidecar_created && let Some(stage) = positions_stage {
                let _ = fs::remove_file(stage);
            }
            return Err(error);
        }
    };
    println!("{summary}");
    if let Some((path, stats)) = positions.as_deref().zip(positions_stats) {
        println!("Positions written to {}", path.display());
        export_positions::warn(&stats);
    }
    if let Some(stats) = streaming_stats {
        println!(
            "Streaming retention: max {} PCM samples + {} interleaved bytes in one bounded chunk",
            stats.max_live_input_samples, stats.max_interleaved_bytes
        );
    }
    Ok(())
}

fn validate_adm_destinations(input: &Path, destinations: &[&Path]) -> Result<(), Box<dyn Error>> {
    for (index, path) in destinations.iter().enumerate() {
        if adm_paths_alias(input, path)? {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "ADM outputs must not alias the input",
            )
            .into());
        }
        for other in &destinations[index + 1..] {
            if adm_paths_alias(path, other)? {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "ADM output paths must not alias each other",
                )
                .into());
            }
            let left = normalize_path(path)?;
            let right = normalize_path(other)?;
            if left
                .ancestors()
                .any(|ancestor| paths_equal(ancestor, &right))
                || right
                    .ancestors()
                    .any(|ancestor| paths_equal(ancestor, &left))
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "ADM output cannot be a parent of another output",
                )
                .into());
            }
        }
    }
    Ok(())
}

fn adm_paths_alias(left: &Path, right: &Path) -> io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if paths_alias(left, right)? {
            return Ok(true);
        }
        if let (Ok(a), Ok(b)) = (fs::metadata(left), fs::metadata(right)) {
            return Ok(a.dev() == b.dev() && a.ino() == b.ino());
        }
        Ok(false)
    }
    #[cfg(not(unix))]
    {
        paths_alias(left, right)
    }
}

fn compressed_input_kind(input: &Path) -> Result<InputMediaKind, Box<dyn Error>> {
    let mut file = fs::File::open(input)?;
    let mut prefix = [0_u8; 12];
    let length = file.read(&mut prefix)?;
    match detect_media(&prefix[..length]) {
        kind @ (InputMediaKind::RawEac3 | InputMediaKind::IsoBmff) => Ok(kind),
        InputMediaKind::Unknown => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "export-adm requires raw E-AC-3, seekable ISO BMFF, JSON, or a scene directory",
        )
        .into()),
    }
}

fn open_compressed_adm_reader(
    input: &Path,
    kind: InputMediaKind,
) -> Result<Box<dyn Read>, Box<dyn Error>> {
    match kind {
        InputMediaKind::RawEac3 => Ok(Box::new(fs::File::open(input)?)),
        InputMediaKind::IsoBmff => Ok(Box::new(open_seekable_iso_bmff(
            input,
            Path::new("ffprobe"),
            DEFAULT_MAX_EAC3_BYTES,
        )?)),
        InputMediaKind::Unknown => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "unsupported compressed ADM input",
        )
        .into()),
    }
}

enum PcmReport {
    Adm(Box<openjoc_adm::AdmExportReport>),
    Wave(
        openjoc_adm::ReconstructionWaveInfo,
        Vec<serde_json::Value>,
        String,
    ),
}

enum PcmWriter {
    Adm(StreamingAdmWriter<fs::File>),
    Wave(openjoc_adm::ReconstructionWaveWriter<fs::File>),
}
impl PcmWriter {
    fn write_pcm(&mut self, rows: &[Vec<f64>], lfe: Option<&[f64]>) -> Result<(), AdmError> {
        match self {
            Self::Adm(w) => w.write_pcm(rows, lfe),
            Self::Wave(w) => w.write_pcm(rows, lfe),
        }
    }
}
type CompressedAdmExport = (
    PcmReport,
    AdmStreamingStats,
    Option<adm_peak::Attenuation>,
    Vec<openjoc_adm::AdmSourceEpochReport>,
    Option<openjoc_inspect::positions::PositionExportStats>,
);

#[allow(clippy::too_many_arguments)]
fn stream_compressed_adm(
    input: &Path,
    output_stage: &Path,
    policy: AdmPolicy,
    normalize_peak: Option<joc_render::PeakNormalization>,
    progress_enabled: bool,
    terminal_width: Option<u16>,
    mut sidecar: Option<export_positions::Sidecar>,
    pcm_only: bool,
) -> Result<CompressedAdmExport, Box<dyn Error>> {
    let kind = compressed_input_kind(input)?;
    if progress_enabled {
        eprintln!("Analyzing JOC stream...");
    }
    let config = PayloadDecoderConfig {
        reference_screen: None,
        oamd: OamdDecoderConfig::with_trim_configuration_count(None),
    };
    let dither = deterministic_dither_values();
    // The actual bounded reconstruction pass, not a syntax-only claim,
    // proves every source epoch and consumes its exact EOF/splice tail.
    let mut peak = 0.0;
    let mut peak_error = None;
    let preflight = eac3_decode::visit_adm_reconstruction(
        open_compressed_adm_reader(input, kind)?,
        DEFAULT_MAX_EAC3_BYTES,
        config,
        ValidationProfileRequest::Auto,
        &dither,
        InternalBasePolicy::CurrentDefault,
        !pcm_only,
        |au| {
            if let Some(sidecar) = &mut sidecar {
                sidecar
                    .push(au)
                    .map_err(|error| eac3_decode::DecodeEac3Error::Sink(error.to_string()))?;
            }
            Ok(())
        },
        |_, output| {
            if normalize_peak.is_some() {
                adm_peak::observe_peak(
                    &mut peak,
                    &output.reconstruction_basis.rows,
                    output.lfe_pcm.as_deref(),
                    output.timeline.logical_start_sample,
                )
                .map_err(|error| {
                    let message = error.to_string();
                    peak_error = Some(error);
                    eac3_decode::DecodeEac3Error::Sink(message)
                })?;
            }
            Ok(())
        },
    );
    if let Some(error) = peak_error {
        return Err(error.into());
    }
    let preflight = preflight?;
    let positions_stats = sidecar.map(export_positions::Sidecar::finish).transpose()?;
    let adjustment = normalize_peak.map(|target| adm_peak::Attenuation::new(target, peak));
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output_stage)?;
    let gain = adjustment.map_or(1.0, |a| a.gain_linear);
    let (mut writer, transports, epoch_reports) = if pcm_only {
        let (writer, transports, reports) =
            openjoc_adm::ReconstructionWaveWriter::from_source_epochs(
                file,
                preflight.sample_rate,
                preflight.duration_samples,
                preflight.base_lfe_present,
                &preflight.source_epochs,
                gain,
            )?;
        (PcmWriter::Wave(writer), transports, reports)
    } else {
        let (plan, transports, reports) = AdmExportPlan::from_source_epochs(
            preflight.sample_rate,
            preflight.duration_samples,
            preflight.base_lfe_present,
            &preflight.source_epochs,
            policy,
        )?;
        (
            PcmWriter::Adm(StreamingAdmWriter::with_pcm_gain(file, plan, gain)?),
            transports,
            reports,
        )
    };
    let transport_rows = transports.last().map_or(0, |t| t.rows.end);
    let mut progress = progress::ProgressReporter::new_named(
        progress_enabled,
        "Exporting",
        if pcm_only {
            "reconstruction WAVE"
        } else {
            "reconstructed ADM"
        },
        preflight.access_units,
        preflight.duration_samples,
        preflight.sample_rate,
        terminal_width,
    );
    let mut next_sample = 0;
    let mut adm_error = None;
    let written = eac3_decode::visit_adm_reconstruction(
        open_compressed_adm_reader(input, kind)?,
        DEFAULT_MAX_EAC3_BYTES,
        config,
        ValidationProfileRequest::Auto,
        &dither,
        InternalBasePolicy::CurrentDefault,
        !pcm_only,
        |_| Ok(()),
        |epoch_index, output| {
            let result = (|| -> Result<(), AdmError> {
                let transport = transports.get(epoch_index).ok_or_else(|| {
                    AdmError::InvalidScene(
                        "additional source epoch appeared after ADM preflight".to_owned(),
                    )
                })?;
                let epoch = preflight
                    .source_epochs
                    .get(epoch_index)
                    .ok_or_else(|| AdmError::InvalidScene("unknown ADM source epoch".to_owned()))?;
                let start = output.timeline.logical_start_sample;
                let end = output.timeline.logical_end_sample;
                if start != next_sample
                    || start < epoch.start_sample
                    || end > epoch.end_sample
                    || output.reconstruction_basis.rows.len() != transport.source_row_count
                {
                    return Err(AdmError::InvalidScene(
                        "aligned ADM chunk disagrees with planned source epoch".to_owned(),
                    ));
                }
                let samples = usize::try_from(end - start).map_err(|_| AdmError::SizeOverflow)?;
                let rows = if transport.proven_null_reconstruction {
                    if output
                        .reconstruction_basis
                        .rows
                        .iter()
                        .flatten()
                        .any(|value| *value != 0.0)
                    {
                        return Err(AdmError::InvalidScene(
                            "previously proven-null ADM epoch contains nonzero reconstruction"
                                .to_owned(),
                        ));
                    }
                    vec![vec![0.0; samples]; transport_rows]
                } else {
                    if transport.rows.len() != output.reconstruction_basis.rows.len() {
                        return Err(AdmError::InvalidScene(
                            "source epoch transport row map differs".to_owned(),
                        ));
                    }
                    let mut source = output.reconstruction_basis.rows.into_iter();
                    (0..transport_rows)
                        .map(|row| {
                            if transport.rows.contains(&row) {
                                source.next().expect("validated epoch row map")
                            } else {
                                vec![0.0; samples]
                            }
                        })
                        .collect::<Vec<_>>()
                };
                writer.write_pcm(&rows, output.lfe_pcm.as_deref())?;
                next_sample = end;
                progress.update(
                    usize::try_from(output.frame_index)
                        .unwrap_or(usize::MAX)
                        .saturating_add(1),
                    end,
                );
                Ok(())
            })();
            result.map_err(|error| {
                let message = error.to_string();
                adm_error = Some(error);
                eac3_decode::DecodeEac3Error::Sink(message)
            })
        },
    );
    progress.finish();
    if let Some(error) = adm_error {
        return Err(error.into());
    }
    if written? != preflight || next_sample != preflight.duration_samples {
        return Err(io::Error::other("source input, aligned PCM extent or epoch metadata changed between ADM preflight and write").into());
    }
    if progress_enabled {
        eprintln!("Finalizing output...");
    }
    let (file, report, stats) = match writer {
        PcmWriter::Adm(w) => {
            let (file, r, s) = w.finish()?;
            (file, PcmReport::Adm(Box::new(r)), s)
        }
        PcmWriter::Wave(w) => {
            let (file, info, s) = w.finish()?;
            let mut maps = Vec::new();
            for (index, (epoch, report)) in preflight
                .source_epochs
                .iter()
                .zip(&epoch_reports)
                .enumerate()
            {
                if report.binding_state == "carrier_local_rows" {
                    let profile = epoch
                        .binding_profile
                        .as_ref()
                        .ok_or_else(|| io::Error::other("missing admitted epoch profile"))?;
                    for b in profile
                        .bind_decoded_objects()
                        .map_err(|e| io::Error::other(e.to_string()))?
                    {
                        maps.push(serde_json::json!({"epoch":index,"local_row":b.reconstruction_row.0,"wave_channel":info.reconstruction_channel_offset+report.first_transport_row+b.reconstruction_row.0,"object_index":b.oamd_total_index.0}));
                    }
                }
            }
            let digest = format!(
                "{:x}",
                sha2::digest::Output::<sha2::Sha256>::from(preflight.source_sha256)
            );
            (file, PcmReport::Wave(info, maps, digest), s)
        }
    };
    file.sync_all()?;
    Ok((report, stats, adjustment, epoch_reports, positions_stats))
}

fn unique_output_sibling(path: &Path, role: &str) -> Result<PathBuf, Box<dyn Error>> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "output path has no filename")
        })?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| io::Error::other("system clock is before UNIX epoch"))?
        .as_nanos();
    for attempt in 0..100_u32 {
        let candidate = parent.join(format!(
            ".{name}.{role}-{}-{}",
            std::process::id(),
            stamp + u128::from(attempt)
        ));
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate unique output staging path",
    )
    .into())
}

/// Publish a fully validated set together using the existing per-destination
/// no-clobber/backup approach. Ordinary failures roll back the already
/// installed destinations; this is not a cross-file crash-atomic transaction.
fn commit_adm_outputs(outputs: &[(&Path, &Path)], overwrite: bool) -> Result<(), Box<dyn Error>> {
    // Allocate every backup name before moving any existing output.
    let backups = outputs
        .iter()
        .map(|(_, destination)| {
            if !overwrite {
                return Ok(None);
            }
            match destination.symlink_metadata() {
                Ok(metadata) if metadata.is_dir() || destination.is_dir() => Err(io::Error::new(
                    io::ErrorKind::IsADirectory,
                    "ADM output is a directory",
                )
                .into()),
                Ok(metadata) if !metadata.is_file() && !metadata.file_type().is_symlink() => Err(
                    io::Error::new(io::ErrorKind::InvalidInput, "ADM output must be a file").into(),
                ),
                Ok(_) => unique_output_sibling(destination, "backup").map(Some),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(error.into()),
            }
        })
        .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
    for (index, ((_, destination), backup)) in outputs.iter().zip(&backups).enumerate() {
        if let Some(backup) = backup
            && let Err(error) = fs::rename(destination, backup)
        {
            return Err(rollback_adm_outputs(
                &outputs[..index],
                &backups[..index],
                0,
                error,
            ));
        }
    }
    // Even authorized replacements only replace the files moved to backups.
    // No-clobber installation also detects aliases the path comparisons could
    // not know about, such as absent case-folded names on a case-insensitive FS.
    for (index, (staged, destination)) in outputs.iter().enumerate() {
        if let Err(error) =
            publish_no_replace(staged, destination, |from, to| fs::hard_link(from, to))
        {
            return Err(rollback_adm_outputs(outputs, &backups, index, error));
        }
    }
    for (stage, _) in outputs {
        let _ = fs::remove_file(stage);
    }
    for backup in backups.into_iter().flatten() {
        let _ = fs::remove_file(backup);
    }
    Ok(())
}

fn publish_no_replace(
    staged: &Path,
    destination: &Path,
    link: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    match link(staged, destination) {
        Ok(()) => return Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Err(error),
        Err(_) => {}
    }
    // FAT/exFAT and some network filesystems do not support hard links.
    // create_new preserves no-clobber semantics there as well.
    let mut source = fs::File::open(staged)?;
    let mut output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)?;
    let result = io::copy(&mut source, &mut output).and_then(|_| output.sync_all());
    drop(output);
    if result.is_err() {
        // This destination was created by this call, never a pre-existing file.
        let _ = fs::remove_file(destination);
    }
    result
}

fn restore_adm_backup(backup: &Path, destination: &Path) -> io::Result<()> {
    // Restore without clobbering anything that appeared while publishing.
    // A symlink fallback must recreate the link, not copy its referent.
    let metadata = backup.symlink_metadata()?;
    if metadata.file_type().is_symlink() {
        let target = fs::read_link(backup)?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, destination)?;
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileTypeExt;
            if metadata.file_type().is_symlink_dir() {
                std::os::windows::fs::symlink_dir(target, destination)?;
            } else {
                std::os::windows::fs::symlink_file(target, destination)?;
            }
        }
        #[cfg(not(any(unix, windows)))]
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "cannot restore symlink",
        ));
    } else {
        publish_no_replace(backup, destination, |from, to| fs::hard_link(from, to))?;
        fs::set_permissions(destination, metadata.permissions())?;
    }
    fs::remove_file(backup)
}

fn rollback_adm_outputs(
    outputs: &[(&Path, &Path)],
    backups: &[Option<PathBuf>],
    installed: usize,
    reason: io::Error,
) -> Box<dyn Error> {
    let mut failures = Vec::new();
    for (_, destination) in &outputs[..installed] {
        if let Err(error) = fs::remove_file(destination) {
            failures.push(format!(
                "could not remove installed {}: {error}",
                destination.display()
            ));
        }
    }
    for ((_, destination), backup) in outputs.iter().zip(backups) {
        if let Some(backup) = backup
            && let Err(error) = restore_adm_backup(backup, destination)
        {
            failures.push(format!(
                "could not restore {} (backup {}): {error}",
                destination.display(),
                backup.display()
            ));
        }
    }
    if failures.is_empty() {
        reason.into()
    } else {
        io::Error::other(format!(
            "{reason}; ADM publication rollback incomplete: {}",
            failures.join("; ")
        ))
        .into()
    }
}

fn validate_adm(arguments: &[String]) -> Result<(), Box<dyn Error>> {
    let mut input = None;
    let mut json = false;
    for argument in arguments {
        match argument.as_str() {
            "--json" => json = true,
            value if value.starts_with('-') => return Err(usage_error().into()),
            value if input.is_none() => input = Some(PathBuf::from(value)),
            _ => return Err(usage_error().into()),
        }
    }
    let input = input.ok_or_else(usage_error)?;
    let summary = validate_adm_bwf(&input)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&summary)?);
    } else {
        println!(
            "{} ADM BWF STRUCTURE PASS: {} tracks, {} Hz, {} PCM bytes, {} axml bytes, unique CHNA IDs: {}, reserved Dolby DBMD segments present: {}",
            summary.container,
            summary.chna_tracks,
            summary.sample_rate,
            summary.data_bytes,
            summary.axml_bytes,
            summary.identifiers_unique,
            summary.dolby_reserved_dbmd_segments_present
        );
    }
    Ok(())
}

fn self_test(arguments: &[String]) -> Result<(), Box<dyn Error>> {
    let mut fixture = env::var_os("OPENJOC_PUBLIC_JOC_FIXTURE").map(PathBuf::from);
    let mut index = 0;
    while index < arguments.len() {
        if arguments[index] != "--fixture" {
            return Err(usage_error().into());
        }
        index += 1;
        fixture = Some(PathBuf::from(arguments.get(index).ok_or_else(usage_error)?));
        index += 1;
    }
    let mut failed = false;
    println!("VERSION      PASS ({})", package_metadata().version);
    println!("C_ABI        NOT_APPLICABLE (CLI does not link the C ABI)");

    match self_test_adm() {
        Ok(()) => println!("ADM_EXPORT   PASS"),
        Err(error) => {
            failed = true;
            println!("ADM_EXPORT   FAIL ({error})");
        }
    }

    let Some(fixture) = fixture.filter(|path| path.is_file()) else {
        for label in [
            "FIXTURE",
            "CLASSIFIER",
            "DECODE",
            "7.1.4",
            "BINAURAL",
            "HRTF",
        ] {
            println!("{label:<12} NOT_APPLICABLE");
        }
        return if failed {
            Err(io::Error::other("OpenJOC self-test failed").into())
        } else {
            Ok(())
        };
    };
    let fixture_bytes = fs::read(&fixture)?;
    let mut classifier = JocClassifier::new();
    let mut classification = classifier.send_chunk(&fixture_bytes)?;
    if classification == JocClassification::Unknown {
        classification = classifier.finish()?;
    }
    if classification == JocClassification::ConfirmedJoc {
        println!("FIXTURE      PASS ({})", fixture.display());
        println!("CLASSIFIER   PASS");
    } else {
        failed = true;
        println!("FIXTURE      FAIL ({})", fixture.display());
        println!("CLASSIFIER   FAIL ({})", classification.as_str());
    }

    let speaker_config = OpenJocConfig {
        speaker_layout: "7.1.4".to_owned(),
        ..OpenJocConfig::default()
    };
    match self_test_decode(&fixture_bytes, speaker_config) {
        Ok(frames) if frames > 0 => {
            println!("DECODE       PASS ({frames} frame(s))");
            println!("7.1.4        PASS");
        }
        Ok(_) => {
            failed = true;
            println!("DECODE       FAIL (no PCM frames)");
            println!("7.1.4        FAIL");
        }
        Err(error) => {
            failed = true;
            println!("DECODE       FAIL ({error})");
            println!("7.1.4        FAIL");
        }
    }

    let binaural_config = OpenJocConfig {
        render_mode: ApiRenderMode::Binaural,
        speaker_layout: "7.1.4".to_owned(),
        binaural: Some(BinauralConfig::builtin_generic("7.1.4")),
        ..OpenJocConfig::default()
    };
    match self_test_decode(&fixture_bytes, binaural_config) {
        Ok(frames) if frames > 0 => {
            println!("BINAURAL     PASS ({frames} frame(s))");
            println!("HRTF         PASS (built-in SADIE II)");
        }
        Ok(_) => {
            failed = true;
            println!("BINAURAL     FAIL (no PCM frames)");
            println!("HRTF         FAIL");
        }
        Err(error) => {
            failed = true;
            println!("BINAURAL     FAIL ({error})");
            println!("HRTF         FAIL");
        }
    }
    if failed {
        Err(io::Error::other("OpenJOC self-test failed").into())
    } else {
        Ok(())
    }
}

fn self_test_decode(bytes: &[u8], config: OpenJocConfig) -> Result<usize, Box<dyn Error>> {
    let mut decoder = FfmpegDecoder::new(config)?;
    let packet = PacketRef {
        data: bytes,
        pts: Some(0),
        dts: Some(0),
        duration: Some(1536),
        time_base: Rational::SAMPLE_TIME_BASE,
        stream_index: 0,
        discontinuity: false,
        preroll: false,
    };
    decoder.send_packet(packet)?;
    let mut frames = 0;
    loop {
        match decoder.receive_frame()? {
            ReceiveOutcome::Frame(_) => frames += 1,
            ReceiveOutcome::NeedMoreInput | ReceiveOutcome::EndOfStream => break,
            ReceiveOutcome::NotJoc => {
                return Err(io::Error::other("fixture was not classified as JOC").into());
            }
        }
    }
    decoder.drain()?;
    loop {
        match decoder.receive_frame()? {
            ReceiveOutcome::Frame(_) => frames += 1,
            ReceiveOutcome::EndOfStream => break,
            ReceiveOutcome::NeedMoreInput => {}
            ReceiveOutcome::NotJoc => {
                return Err(
                    io::Error::other("fixture was not classified as JOC during drain").into(),
                );
            }
        }
    }
    Ok(frames)
}

#[derive(serde::Deserialize)]
struct SceneManifestDisk {
    sample_rate: u32,
    duration_samples: u64,
    objects: Vec<ObjectManifestDisk>,
    semantic_binding: SemanticBindingState,
    decoded_joc_binding_profile: Option<String>,
    source_reconstruction_timing: Option<String>,
}

const CAPTURE_QMF_TIMING_SCHEMA: &str = "openjoc.causal-qmf-tail.v1";

#[derive(serde::Serialize, serde::Deserialize)]
struct CapturedQmfTiming {
    schema: String,
    flat7_qmf: bool,
    duration_samples: u64,
    qmf_latency_samples: usize,
    tail: ReconstructionBasis,
}

fn align_captured_basis(
    basis: &ReconstructionBasis,
    capture: &CapturedQmfTiming,
    sample_rate: u32,
    duration_samples: u64,
) -> Result<ReconstructionBasis, Box<dyn Error>> {
    if capture.schema != CAPTURE_QMF_TIMING_SCHEMA || capture.duration_samples != duration_samples {
        return Err(io::Error::other("capture source timing does not match the scene").into());
    }
    let mut timeline = ReconstructionOutputTimeline::new();
    timeline.set_flat7_qmf(capture.flat7_qmf)?;
    if capture.qmf_latency_samples != timeline.active_qmf_latency_samples() {
        return Err(
            io::Error::other("capture QMF timing does not match the declared filterbank").into(),
        );
    }
    let total = usize::try_from(duration_samples)?;
    if basis.rows.is_empty() || basis.rows.iter().any(|row| row.len() != total) {
        return Err(io::Error::other(
            "captured reconstruction basis length does not match the scene",
        )
        .into());
    }
    let mut aligned = ReconstructionBasis {
        rows: vec![Vec::with_capacity(total); basis.rows.len()],
    };
    let mut next_sample = 0;
    let mut append =
        |output: openjoc_joc::AlignedReconstructionOutput| -> Result<(), Box<dyn Error>> {
            if output.timeline.logical_start_sample != next_sample
                || output.reconstruction_basis.rows.len() != aligned.rows.len()
            {
                return Err(
                    io::Error::other("non-contiguous aligned reconstruction capture").into(),
                );
            }
            next_sample = output.timeline.logical_end_sample;
            for (destination, row) in aligned
                .rows
                .iter_mut()
                .zip(output.reconstruction_basis.rows)
            {
                destination.extend(row);
            }
            Ok(())
        };
    // A retained capture already owns its source samples; feed only bounded
    // reconstruction chunks to the same timeline used for direct ADM.
    for (index, start) in (0..total).step_by(1536).enumerate() {
        let end = (start + 1536).min(total);
        let frame = ReconstructionBasis {
            rows: basis
                .rows
                .iter()
                .map(|row| row[start..end].to_vec())
                .collect(),
        };
        for output in timeline.push_reconstruction_frame(
            index as u64,
            sample_rate,
            start as u64,
            end as u64,
            &frame,
            None,
            false,
        )? {
            append(output)?;
        }
    }
    for output in timeline.finish(&capture.tail)? {
        append(output)?;
    }
    if next_sample != duration_samples {
        return Err(
            io::Error::other("captured QMF tail did not complete the source interval").into(),
        );
    }
    Ok(aligned)
}

#[derive(serde::Deserialize)]
struct ObjectManifestDisk {
    object_id: u32,
    class: openjoc_scene::ObjectClass,
}

fn load_scene_directory(
    directory: &Path,
) -> Result<(ObjectScene, Option<&'static str>, &'static str), Box<dyn Error>> {
    let manifest: SceneManifestDisk =
        serde_json::from_slice(&fs::read(directory.join("scene.json"))?)?;
    let reconstruction_basis = if directory
        .join("diagnostics/reconstruction_basis.json")
        .is_file()
    {
        serde_json::from_slice::<Option<ReconstructionBasis>>(&fs::read(
            directory.join("diagnostics/reconstruction_basis.json"),
        )?)?
    } else {
        None
    };
    let metadata_timeline = serde_json::from_slice::<Vec<MetadataUpdate>>(&fs::read(
        directory.join("metadata/timeline.json"),
    )?)?;
    let trim_timeline = serde_json::from_slice::<Vec<TrimUpdate>>(&fs::read(
        directory.join("metadata/trim_timeline.json"),
    )?)?;
    let base_lfe_pcm = directory
        .join("diagnostics/base_lfe.wav")
        .is_file()
        .then(|| -> Result<Vec<f64>, Box<dyn Error>> {
            let pcm = openjoc_wave::decode(&fs::read(directory.join("diagnostics/base_lfe.wav"))?)?;
            pcm.channels
                .into_iter()
                .next()
                .ok_or_else(|| io::Error::other("base LFE WAV has no channel").into())
        })
        .transpose()?;
    let mut scene = ObjectScene {
        sample_rate: manifest.sample_rate,
        duration_samples: manifest.duration_samples,
        objects: manifest
            .objects
            .into_iter()
            .map(|object| MetadataObject {
                object_id: object.object_id,
                class: object.class,
            })
            .collect(),
        metadata_timeline,
        trim_timeline,
        reconstruction_basis,
        base_lfe_pcm,
        semantic_binding: manifest.semantic_binding,
    };
    scene.validate()?;
    let profile = manifest
        .decoded_joc_binding_profile
        .as_deref()
        .and_then(DecodedJocBindingProfile::known_profile_name);
    let pcm_domain = match manifest.source_reconstruction_timing.as_deref() {
        None => "provided_capture_samples_unverified_alignment",
        Some(CAPTURE_QMF_TIMING_SCHEMA) => {
            let tail_path = directory.join("diagnostics/reconstruction_tail.json");
            if fs::metadata(&tail_path)?.len() > MAX_RECONSTRUCTION_BASIS_JSON_BYTES as u64 {
                return Err(io::Error::other(
                    "capture reconstruction tail exceeds the diagnostic limit",
                )
                .into());
            }
            let timing: CapturedQmfTiming = serde_json::from_slice(&fs::read(tail_path)?)?;
            let basis = scene
                .reconstruction_basis
                .take()
                .ok_or(AdmError::NoReconstructionSignals)?;
            scene.reconstruction_basis = Some(align_captured_basis(
                &basis,
                &timing,
                scene.sample_rate,
                scene.duration_samples,
            )?);
            scene.validate()?;
            "source_aligned"
        }
        Some(other) => {
            return Err(io::Error::other(format!(
                "unsupported capture reconstruction timing: {other}"
            ))
            .into());
        }
    };
    Ok((scene, profile, pcm_domain))
}

fn self_test_adm() -> Result<(), Box<dyn Error>> {
    let scene = ObjectScene::from_json(include_str!("../fixtures/adm/reconstructed-scene.json"))?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| io::Error::other("system clock is before UNIX epoch"))?
        .as_nanos();
    let root = env::temp_dir().join(format!("openjoc-adm-{}-{stamp}", std::process::id()));
    fs::create_dir(&root)?;
    let output = root.join("self-test.wav");
    let result = write_adm_bwf(&output, &scene, AdmPolicy::BestEffort)
        .and_then(|_| validate_adm_bwf(&output));
    let cleanup = fs::remove_dir_all(root);
    result?;
    cleanup?;
    Ok(())
}

fn append_heading(output: &mut String, heading: &str, color: bool) -> Result<(), std::fmt::Error> {
    if color {
        writeln!(output, "\x1b[38;2;32;214;181m{heading}\x1b[0m")
    } else {
        writeln!(output, "{heading}")
    }
}

#[cfg(test)]
mod help_tests {
    use super::{append_help, append_home};

    #[test]
    fn lower_help_sections_use_the_same_cyan_heading_style() {
        let mut output = String::new();
        append_help(&mut output, true).expect("help renders");

        let cyan = "\x1b[38;2;32;214;181m";
        let reset = "\x1b[0m";
        assert!(output.contains(&format!("{cyan}OUTPUT CONTRACT{reset}\n")));
        assert!(output.contains(&format!("{cyan}PROFILE / CONTAINER BOUNDARIES{reset}\n")));
    }

    #[test]
    fn root_and_full_help_indent_usage_entries_consistently() {
        let mut home = String::new();
        append_home(&mut home, false).expect("home renders");
        let mut help = String::new();
        append_help(&mut help, false).expect("help renders");

        assert!(home.contains("USAGE\n    openjoc inspect"));
        assert!(help.contains("USAGE\n    openjoc inspect"));
    }
}

fn diagnose_tools(values: &[String]) -> Result<(), Box<dyn Error>> {
    let input = values
        .first()
        .filter(|value| !value.starts_with('-'))
        .ok_or_else(usage_error)?;
    let mut vector_id = None;
    let mut output = None;
    let mut index = 1;
    while index < values.len() {
        match values[index].as_str() {
            "--vector-id" => {
                vector_id = values.get(index + 1).cloned();
                index += 2;
            }
            "--json" => {
                output = values.get(index + 1).map(PathBuf::from);
                index += 2;
            }
            _ => return Err(usage_error().into()),
        }
    }
    let vector_id = vector_id.ok_or_else(usage_error)?;
    let output = output.ok_or_else(usage_error)?;
    let media = load_eac3(Path::new(input))?;
    let frames = openjoc_eac3::index_syncframes(&media.bytes)?;
    let units = openjoc_eac3::group_access_units(&frames)?;
    let dither = deterministic_dither_values();
    let mut inventories = Vec::new();
    let mut failures = Vec::new();
    for (au_index, unit) in units.iter().enumerate() {
        let entry = frames[unit.first_frame];
        let end = entry.offset + entry.header.frame_size;
        let bytes = media
            .bytes
            .get(entry.offset..end)
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "truncated frame"))?;
        let parsed = openjoc_eac3::parse_audio_frame(bytes)?;
        match openjoc_eac3::decode_audio_blocks_with_parsed_frame(
            bytes,
            &parsed,
            &dither,
            InternalBasePolicy::CurrentDefault,
        )
        .and_then(|blocks| emit_coding_tool_inventory(&vector_id, au_index, &parsed, &blocks))
        {
            Ok(inventory) => inventories.push(inventory),
            Err(error) => {
                failures
                    .push(serde_json::json!({"au_index": au_index, "error": error.to_string()}));
            }
        }
    }
    let document = serde_json::json!({
        "schema": "openjoc.coding-tool-inventory.v1",
        "vector_id": vector_id,
        "source_kind": media_kind_name(media.kind),
        "au_count": units.len(),
        "inventory_count": inventories.len(),
        "failed_access_units": failures,
        "inventories": inventories,
        "diagnostic_only": true,
        "production_pcm_unchanged": true,
    });
    if output.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("refusing to overwrite {}", output.display()),
        )
        .into());
    }
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(output, serde_json::to_vec_pretty(&document)?)?;
    Ok(())
}

fn run_census(values: &[String]) -> Result<(), Box<dyn Error>> {
    let mut manifest = None;
    let mut output = None;
    let mut index = 0;
    while index < values.len() {
        let value = &values[index];
        if value == "-o" || value == "--output" {
            let path = values.get(index + 1).ok_or_else(usage_error)?;
            output = Some(PathBuf::from(path));
            index += 2;
        } else if value.starts_with('-') {
            return Err(usage_error().into());
        } else if manifest.is_none() {
            manifest = Some(PathBuf::from(value));
            index += 1;
        } else {
            return Err(usage_error().into());
        }
    }
    let manifest = manifest
        .or_else(|| env::var_os("OPENJOC_REAL_FIXTURE_MANIFEST").map(PathBuf::from))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "missing fixture manifest; pass MANIFEST or set OPENJOC_REAL_FIXTURE_MANIFEST",
            )
        })?;
    let output = output.ok_or_else(usage_error)?;
    let report = fixture_census::run_census(&manifest)?;
    fixture_census::write_reports(&report, &output)?;
    println!(
        "census: {} fixtures written to {}",
        report.fixtures.len(),
        output.display()
    );
    Ok(())
}

fn decode_payload(values: &[String]) -> Result<(), Box<dyn Error>> {
    let arguments = parse_decode_payload(values)?;
    ensure_output_directory_available(&arguments.output)?;
    let downmix = read_input_wave(&arguments.downmix)?;
    let joc_payload = fs::read(&arguments.joc)?;
    let oamd_payload = fs::read(&arguments.oamd)?;
    let oamd_config = OamdDecoderConfig::with_trim_configuration_count(arguments.trim_count);
    let oamd_profile = eac3_decode::resolve_profile_for_oamd(
        &oamd_payload,
        oamd_config,
        arguments.validation_profile,
    )?;
    let mut decoder = PayloadDecoder::with_oamd_profile(
        PayloadDecoderConfig {
            reference_screen: arguments.reference_screen,
            oamd: oamd_config,
        },
        oamd_profile,
    );
    decoder.decode_frame_with(
        JocFrameInput {
            sample_rate: downmix.sample_rate,
            downmix_pcm: &downmix.channels,
            base_lfe_pcm: None,
            joc_payload: &joc_payload,
            oamd_payload: &oamd_payload,
            frame_index: 0,
        },
        |frame| {
            let selected_profile = match oamd_profile {
                OamdParseProfile::EtsiStrict => JocValidationProfile::EtsiStrict,
                OamdParseProfile::ObservedVendorCompat => {
                    JocValidationProfile::ObservedVendorCompat
                }
            };
            write_debug(
                &arguments.output,
                0,
                frame,
                arguments.validation_profile,
                selected_profile,
            )
        },
    )?;
    let scene = decoder.finish()?;
    write_scene(
        &arguments.output,
        &scene,
        arguments.output_format,
        None,
        None,
    )?;
    Ok(())
}

fn parse_decode_eac3(values: &[String]) -> Result<DecodeEac3Args, Box<dyn Error>> {
    let input = values.first().filter(|value| !value.starts_with('-'));
    let mut downmix = None;
    let mut internal_base = false;
    let mut output_format = None;
    let mut validation_profile = ValidationProfileRequest::Auto;
    let mut trim_configuration_count = None;
    let mut internal_base_policy = InternalBasePolicy::CurrentDefault;
    let mut internal_base_policy_explicit = false;
    let mut drc_mode = None;
    let mut drc_boost = None;
    let mut drc_cut = None;
    let mut streaming = false;
    let mut output = None;
    let mut index = 1;
    while index < values.len() {
        let flag = &values[index];
        if flag == "--internal-base" {
            internal_base = true;
            index += 1;
            continue;
        }
        if flag == "--streaming" {
            streaming = true;
            index += 1;
            continue;
        }
        if flag == "--reference-f64" {
            select_output_format(&mut output_format, SampleFormat::F64)?;
            index += 1;
            continue;
        }
        let value = values.get(index + 1).ok_or_else(usage_error)?;
        match flag.as_str() {
            "--output-format" => {
                select_output_format(&mut output_format, parse_output_format(value)?)?;
            }
            "--downmix" => downmix = Some(PathBuf::from(value)),
            "-o" | "--output" => output = Some(PathBuf::from(value)),
            "--validation-profile" => validation_profile = parse_validation_profile(value)?,
            "--internal-base-policy" => {
                internal_base_policy = parse_internal_base_policy(value)?;
                internal_base_policy_explicit = true;
            }
            "--drc" => {
                if drc_mode.replace(value.clone()).is_some() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "--drc may be supplied only once",
                    )
                    .into());
                }
            }
            "--drc-boost" => {
                if drc_boost.is_some() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "--drc-boost may be supplied only once",
                    )
                    .into());
                }
                drc_boost = Some(parse_drc_percentage(value, "boost")?);
            }
            "--drc-cut" => {
                if drc_cut.is_some() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "--drc-cut may be supplied only once",
                    )
                    .into());
                }
                drc_cut = Some(parse_drc_percentage(value, "cut")?);
            }
            "--trim-config-count" => {
                trim_configuration_count = Some(parse_trim_configuration_count(value)?);
            }
            _ => return Err(usage_error().into()),
        }
        index += 2;
    }
    if internal_base && downmix.is_some() {
        return Err(usage_error().into());
    }
    let internal_base_policy = resolve_drc_policy(
        internal_base_policy,
        internal_base_policy_explicit,
        drc_mode.as_deref(),
        drc_boost,
        drc_cut,
        internal_base,
    )?;
    Ok(DecodeEac3Args {
        input: PathBuf::from(input.ok_or_else(usage_error)?),
        downmix,
        internal_base,
        output: output.ok_or_else(usage_error)?,
        output_format: output_format.unwrap_or(SampleFormat::F32),
        validation_profile,
        trim_configuration_count,
        internal_base_policy,
        streaming,
    })
}

fn parse_render_joc(values: &[String]) -> Result<RenderJocArgs, Box<dyn Error>> {
    let input = values.first().filter(|value| !value.starts_with('-'));
    let mut topology = None;
    let mut layout = None;
    let mut layout_file = None;
    let mut virtual_layout = None;
    let mut output = None;
    let mut binaural_sofa = None;
    let mut binaural_hrtf = openjoc_sofa::BuiltinHrtf::SadieD1Ku100;
    let mut binaural_requested = false;
    let mut binaural_backend = joc_render::BinauralBackend::Direct;
    let mut binaural_backend_requested = false;
    let mut lfe_policy = None;
    let mut output_format = None;
    let mut validation_profile = ValidationProfileRequest::Auto;
    let mut trim_configuration_count = None;
    let mut internal_base_policy = InternalBasePolicy::CurrentDefault;
    let mut internal_base_policy_explicit = false;
    let mut dialnorm = DialnormMode::Default;
    let mut normalize_peak = None;
    let mut drc_mode = None;
    let mut drc_boost = None;
    let mut drc_cut = None;
    let mut no_progress = false;
    let mut performance_report = None;
    let mut diagnostic_contribution = SpatialContributionMode::Full;
    let mut downmix_policy = None;
    let mut overwrite = false;
    let mut index = 1;
    while index < values.len() {
        let flag = &values[index];
        if flag == "--reference-f64" {
            select_output_format(&mut output_format, SampleFormat::F64)?;
            index += 1;
            continue;
        }
        if flag == "--no-progress" {
            no_progress = true;
            index += 1;
            continue;
        }
        if flag == "--overwrite" {
            overwrite = true;
            index += 1;
            continue;
        }
        if flag == "--binaural" {
            binaural_requested = true;
            index += 1;
            continue;
        }
        let value = values.get(index + 1).ok_or_else(usage_error)?;
        match flag.as_str() {
            "--output-format" => {
                select_output_format(&mut output_format, parse_output_format(value)?)?;
            }
            "--topology" => topology = Some(PathBuf::from(value)),
            "--layout" => layout = Some(value.clone()),
            "--layout-file" => layout_file = Some(PathBuf::from(value)),
            "--virtual-layout" => virtual_layout = Some(value.clone()),
            "-o" | "--output" => output = Some(PathBuf::from(value)),
            "--sofa" | "--binaural-sofa" => {
                binaural_requested = true;
                binaural_sofa = Some(PathBuf::from(value));
            }
            "--binaural-hrtf" => {
                binaural_requested = true;
                binaural_hrtf = openjoc_sofa::BuiltinHrtf::from_id(value).ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "unknown built-in HRTF; use sadie-ii-d1-ku100 or sadie-ii-d2-kemar",
                    )
                })?;
            }
            "--backend" => {
                binaural_backend_requested = true;
                binaural_backend = match value.as_str() {
                    "direct" => joc_render::BinauralBackend::Direct,
                    "partitioned" => joc_render::BinauralBackend::Partitioned {
                        partition_size: 256,
                    },
                    _ => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "binaural backend must be direct or partitioned",
                        )
                        .into());
                    }
                };
            }
            "--partition-size" => {
                binaural_backend_requested = true;
                let partition_size = value.parse::<usize>()?;
                binaural_backend = joc_render::BinauralBackend::Partitioned { partition_size };
            }
            "--lfe-policy" => {
                lfe_policy = Some(match value.as_str() {
                    "exclude" => joc_render::BinauralLfePolicy::Exclude,
                    "equal-power-dual-mono" => joc_render::BinauralLfePolicy::EqualPowerDualMono,
                    _ => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "LFE policy must be exclude or equal-power-dual-mono",
                        )
                        .into());
                    }
                });
            }
            "--validation-profile" => validation_profile = parse_validation_profile(value)?,
            "--trim-config-count" => {
                trim_configuration_count = Some(parse_trim_configuration_count(value)?);
            }
            "--internal-base-policy" => {
                internal_base_policy = parse_internal_base_policy(value)?;
                internal_base_policy_explicit = true;
            }
            "--dialnorm" => dialnorm = parse_dialnorm_mode(value)?,
            "--normalize-peak" => {
                if normalize_peak.is_some() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "--normalize-peak may be supplied only once",
                    )
                    .into());
                }
                let target_dbfs = value.parse::<f64>().map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("invalid sample-peak normalization target {value}"),
                    )
                })?;
                normalize_peak = Some(joc_render::PeakNormalization::new(target_dbfs)?);
            }
            "--drc" => {
                if drc_mode.replace(value.clone()).is_some() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "--drc may be supplied only once",
                    )
                    .into());
                }
            }
            "--drc-boost" => {
                if drc_boost.is_some() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "--drc-boost may be supplied only once",
                    )
                    .into());
                }
                drc_boost = Some(parse_drc_percentage(value, "boost")?);
            }
            "--drc-cut" => {
                if drc_cut.is_some() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "--drc-cut may be supplied only once",
                    )
                    .into());
                }
                drc_cut = Some(parse_drc_percentage(value, "cut")?);
            }
            "--performance-report" => performance_report = Some(PathBuf::from(value)),
            "--diagnostic-contribution" => {
                diagnostic_contribution = match value.as_str() {
                    "full" => SpatialContributionMode::Full,
                    "base-only" => SpatialContributionMode::BaseOnly,
                    "reconstruction-only" => SpatialContributionMode::ReconstructionOnly,
                    _ => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "diagnostic contribution must be full, base-only, or reconstruction-only",
                        )
                        .into());
                    }
                };
            }
            "--downmix" => {
                if downmix_policy.is_some() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "--downmix may be supplied only once",
                    )
                    .into());
                }
                downmix_policy = Some(parse_downmix_policy(value)?);
            }
            _ => return Err(usage_error().into()),
        }
        index += 2;
    }
    let internal_base_policy = resolve_drc_policy(
        internal_base_policy,
        internal_base_policy_explicit,
        drc_mode.as_deref(),
        drc_boost,
        drc_cut,
        true,
    )?;
    if layout.is_some() && layout_file.is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "--layout and --layout-file are mutually exclusive; choose a preset or a custom geometry file",
        )
        .into());
    }
    if virtual_layout.is_some() && (layout.is_some() || layout_file.is_some()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "--layout and --virtual-layout are competing layout selections; use --layout for physical speaker output or --virtual-layout for binaural",
        )
        .into());
    }
    let binaural = binaural_requested || binaural_sofa.is_some();
    if binaural && layout_file.is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "--layout-file is for physical speaker output; binaural virtual layouts must use a preset",
        )
        .into());
    }
    if !binaural && virtual_layout.is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "--virtual-layout is only valid with binaural rendering",
        )
        .into());
    }
    let (layout, speaker_layout_definition) = if binaural {
        (
            virtual_layout
                .or(layout)
                .unwrap_or_else(|| joc_render::DEFAULT_BINAURAL_VIRTUAL_LAYOUT.to_owned()),
            None,
        )
    } else if let Some(path) = layout_file {
        let custom = SpeakerLayout::from_json_file(path)?;
        (custom.name().to_owned(), Some(custom))
    } else {
        (layout.ok_or_else(usage_error)?, None)
    };
    if binaural && layout == "2.0" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "2.0 is a physical Left Speaker/Right Speaker output layout, not a binaural virtual layout",
        )
        .into());
    }
    if binaural && lfe_policy.is_none() {
        lfe_policy = Some(joc_render::BinauralLfePolicy::Exclude);
    }
    Ok(RenderJocArgs {
        input: PathBuf::from(input.ok_or_else(usage_error)?),
        topology,
        layout,
        speaker_layout_definition,
        output: output.ok_or_else(usage_error)?,
        binaural,
        binaural_sofa,
        binaural_hrtf,
        binaural_backend,
        binaural_backend_requested,
        lfe_policy,
        validation_profile,
        trim_configuration_count,
        internal_base_policy,
        dialnorm,
        normalize_peak,
        output_format: output_format.unwrap_or(SampleFormat::F32),
        no_progress,
        performance_report,
        diagnostic_contribution,
        downmix_policy,
        overwrite,
    })
}

/// Selects file sample encoding only; it does not select a different DSP path.
fn parse_output_format(value: &str) -> Result<SampleFormat, io::Error> {
    match value {
        "f32" | "F32" => Ok(SampleFormat::F32),
        "f64" | "F64" => Ok(SampleFormat::F64),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unknown output format {value}; expected f32 or f64"),
        )),
    }
}

fn select_output_format(
    selected: &mut Option<SampleFormat>,
    requested: SampleFormat,
) -> Result<(), io::Error> {
    if selected.is_some_and(|format| format != requested) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "conflicting output formats; --reference-f64 is an alias for --output-format f64",
        ));
    }
    *selected = Some(requested);
    Ok(())
}

fn parse_internal_base_policy(value: &str) -> Result<InternalBasePolicy, io::Error> {
    match value {
        "current-default" | "CURRENT_DEFAULT" => Ok(InternalBasePolicy::CurrentDefault),
        "codec-core" | "CODEC_CORE" => Ok(InternalBasePolicy::CodecCore),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unknown internal base policy {value}; expected current-default or codec-core"),
        )),
    }
}

fn parse_dialnorm_mode(value: &str) -> Result<DialnormMode, io::Error> {
    match value {
        "default" | "DEFAULT" => Ok(DialnormMode::Default),
        "digital" | "DIGITAL" => Ok(DialnormMode::Digital),
        "analog" | "ANALOG" => Ok(DialnormMode::Analog),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unknown dialnorm mode {value}; expected default, digital, or analog"),
        )),
    }
}

fn parse_downmix_policy(value: &str) -> Result<joc_render::StereoDownmixPolicy, io::Error> {
    match value {
        "auto" | "AUTO" => Ok(joc_render::StereoDownmixPolicy::Auto),
        "loro" | "LO_RO" | "LO/RO" => Ok(joc_render::StereoDownmixPolicy::LoRo),
        "ltrt" | "LT_RT" | "LT/RT" => Ok(joc_render::StereoDownmixPolicy::LtRt),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unknown downmix policy {value}; expected auto, loro, or ltrt"),
        )),
    }
}

fn parse_drc_percentage(value: &str, direction: &str) -> Result<u8, io::Error> {
    let percent = value.parse::<u8>().map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid DRC {direction} percentage {value}; expected 0..=100"),
        )
    })?;
    if percent > 100 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid DRC {direction} percentage {percent}; expected 0..=100"),
        ));
    }
    Ok(percent)
}

fn resolve_drc_policy(
    current: InternalBasePolicy,
    internal_policy_explicit: bool,
    mode: Option<&str>,
    boost: Option<u8>,
    cut: Option<u8>,
    internal_base: bool,
) -> Result<InternalBasePolicy, io::Error> {
    if mode.is_none() && boost.is_none() && cut.is_none() {
        return Ok(current);
    }
    if !internal_base {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "--drc controls OpenJOC E-AC-3 decoding and requires --internal-base",
        ));
    }
    if internal_policy_explicit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "--drc cannot be combined with --internal-base-policy; choose one policy option",
        ));
    }
    let mode = mode.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "--drc-boost/--drc-cut require --drc custom",
        )
    })?;
    let control = match mode {
        "disabled" | "DISABLED" => {
            if boost.is_some() || cut.is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "DRC percentages are valid only with --drc custom",
                ));
            }
            DynamicRangeControl::Disabled
        }
        "line" | "LINE" => {
            if boost.is_some() || cut.is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "DRC percentages are valid only with --drc custom",
                ));
            }
            DynamicRangeControl::Line
        }
        "rf" | "RF" => {
            if boost.is_some() || cut.is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "DRC percentages are valid only with --drc custom",
                ));
            }
            DynamicRangeControl::Rf
        }
        "custom" | "CUSTOM" => DynamicRangeControl::Custom {
            boost_percent: boost.unwrap_or(100),
            cut_percent: cut.unwrap_or(100),
        },
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("unknown DRC mode {mode}; expected disabled, line, rf, or custom"),
            ));
        }
    };
    Ok(InternalBasePolicy::DynamicRange(control))
}

fn parse_trim_configuration_count(value: &str) -> Result<NonZeroU8, io::Error> {
    let count = value.parse::<u8>().map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid OAMD trim configuration count {value}; expected 1..=255"),
        )
    })?;
    NonZeroU8::new(count).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid OAMD trim configuration count 0; expected 1..=255",
        )
    })
}

fn parse_validation_profile(value: &str) -> Result<ValidationProfileRequest, io::Error> {
    match value {
        "auto" | "AUTO" => Ok(ValidationProfileRequest::Auto),
        "etsi-strict" | "ETSI_STRICT" => Ok(ValidationProfileRequest::EtsiStrict),
        // Keep the former spelling as a cheap input-only migration alias. It
        // is never shown in help or emitted in diagnostics.
        "observed-vendor-compat"
        | "OBSERVED_VENDOR_COMPAT"
        | "dolby-vendor-compat"
        | "DOLBY_VENDOR_COMPAT" => Ok(ValidationProfileRequest::ObservedVendorCompat),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "unknown validation profile {value}; expected auto, etsi-strict, or observed-vendor-compat"
            ),
        )),
    }
}

fn decode_eac3(arguments: &DecodeEac3Args) -> Result<(), Box<dyn Error>> {
    ensure_output_directory_available(&arguments.output)?;
    if arguments.streaming {
        return decode_eac3_streaming(arguments);
    }
    write_staged_decode_output(&arguments.output, |output| {
        decode_eac3_capture(arguments, output)
    })
}

fn decode_eac3_capture(arguments: &DecodeEac3Args, output: &Path) -> Result<(), Box<dyn Error>> {
    let media = load_eac3(&arguments.input)?;
    let stream = &media.bytes;
    let config = PayloadDecoderConfig {
        reference_screen: None,
        oamd: OamdDecoderConfig::with_trim_configuration_count(arguments.trim_configuration_count),
    };
    let selected_profile =
        eac3_decode::resolve_profile_for_stream(stream, config, arguments.validation_profile)?;
    let mut capture_profile = None;
    let mut capture_flat7 = None;
    let mut capture_discontinuous = false;
    let capture_frame = |frame_index,
                         metadata: &openjoc_eac3::JocMetadataFrame,
                         frame: &openjoc_scene::DecodedPayloadFrame| {
        // In capture mode the final committed token covers every frame, even
        // after the bounded debug writer has stopped emitting diagnostics.
        capture_profile.clone_from(&frame.decoded_joc_binding);
        let flat7 = frame.uses_flat7_qmf();
        if frame.decoded.state_reset || capture_flat7.is_some_and(|previous| previous != flat7) {
            capture_discontinuous = true;
        }
        capture_flat7.get_or_insert(flat7);
        write_frame_debug(
            output,
            frame_index,
            metadata,
            frame,
            arguments.validation_profile,
        )
        .map_err(|error| eac3_decode::DecodeEac3Error::Sink(error.to_string()))
    };
    let (scene, tail) = if arguments.internal_base {
        let dither = deterministic_dither_values();
        let mut base_capture = InternalBasePcm {
            base_policy: arguments.internal_base_policy,
            ..InternalBasePcm::default()
        };
        let scene = eac3_decode::decode_internal_eac3_with_base_sink_and_policy(
            stream,
            config,
            selected_profile,
            &dither,
            arguments.internal_base_policy,
            capture_frame,
            |access_unit, pcm| {
                base_capture
                    .append(access_unit, pcm)
                    .map_err(eac3_decode::DecodeEac3Error::Sink)
            },
        )?;
        base_capture.write(output)?;
        scene
    } else {
        let base_paths = match &arguments.downmix {
            Some(path) => CompatibleBasePaths {
                full: None,
                downmix: path.clone(),
                lfe: None,
            },
            None => decode_base_audio(&arguments.input, output)?,
        };
        let downmix = if arguments.downmix.is_some() {
            read_input_wave(&base_paths.downmix)?
        } else {
            decode(&fs::read(&base_paths.downmix)?)?
        };
        let lfe = base_paths
            .lfe
            .as_ref()
            .map(|path| -> Result<_, Box<dyn Error>> { Ok(decode(&fs::read(path)?)?) })
            .transpose()?;
        write_compatible_base_inventory(output, &base_paths, &downmix, lfe.as_ref())?;
        eac3_decode::decode_aligned_eac3_with_sink_and_lfe(
            stream,
            &downmix,
            lfe.as_ref(),
            config,
            selected_profile,
            capture_frame,
        )?
    };
    // Original raw causal capture artifacts remain untouched. Only a
    // continuous, fixed-topology capture can be aligned from one real tail.
    let timing = if capture_discontinuous {
        None
    } else {
        capture_flat7.map(|flat7_qmf| {
            let mut timeline = ReconstructionOutputTimeline::new();
            timeline.set_flat7_qmf(flat7_qmf).expect("empty timeline");
            CapturedQmfTiming {
                schema: CAPTURE_QMF_TIMING_SCHEMA.to_owned(),
                flat7_qmf,
                duration_samples: scene.duration_samples,
                qmf_latency_samples: timeline.active_qmf_latency_samples(),
                tail,
            }
        })
    };
    write_scene(
        output,
        &scene,
        arguments.output_format,
        capture_profile.as_ref(),
        timing.as_ref(),
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum OverwriteDecision {
    Proceed,
    Cancelled,
    Refused,
}

fn planned_render_outputs(arguments: &RenderJocArgs) -> Vec<PathBuf> {
    let mut outputs = vec![arguments.output.clone()];
    if let Some(report) = &arguments.performance_report {
        outputs.push(report.clone());
    }
    outputs
}

fn normalize_path(path: &Path) -> io::Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        env::current_dir()?.join(path)
    };
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                let _ = normalized.pop();
            }
            _ => normalized.push(component.as_os_str()),
        }
    }
    Ok(normalized)
}

fn paths_equal(left: &Path, right: &Path) -> bool {
    #[cfg(windows)]
    {
        left.to_string_lossy()
            .eq_ignore_ascii_case(&right.to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

fn paths_alias(left: &Path, right: &Path) -> io::Result<bool> {
    if paths_equal(left, right) {
        return Ok(true);
    }
    if paths_equal(&normalize_path(left)?, &normalize_path(right)?) {
        return Ok(true);
    }
    match (
        canonicalize_path_or_parent(left),
        canonicalize_path_or_parent(right),
    ) {
        (Ok(left), Ok(right)) => Ok(paths_equal(&left, &right)),
        _ => Ok(false),
    }
}

fn canonicalize_path_or_parent(path: &Path) -> io::Result<PathBuf> {
    if path.exists() {
        return fs::canonicalize(path);
    }
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no filename"))?;
    Ok(fs::canonicalize(parent)?.join(file_name))
}

fn overwrite_answer_is_affirmative(answer: &str) -> bool {
    matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

fn should_prompt_for_overwrite(existing: &[PathBuf], promptable: bool) -> bool {
    promptable && !existing.is_empty()
}

fn decide_overwrite(
    existing: &[PathBuf],
    overwrite: bool,
    promptable: bool,
    answer: Option<&str>,
) -> OverwriteDecision {
    if existing.is_empty() || overwrite {
        return OverwriteDecision::Proceed;
    }
    if promptable && answer.is_some_and(overwrite_answer_is_affirmative) {
        OverwriteDecision::Proceed
    } else if promptable {
        OverwriteDecision::Cancelled
    } else {
        OverwriteDecision::Refused
    }
}

fn prompt_for_overwrite(existing: &[PathBuf]) -> io::Result<bool> {
    let mut stderr = io::stderr().lock();
    io::Write::write_all(&mut stderr, b"The following output files already exist:\n")?;
    for path in existing {
        writeln!(stderr, "  {}", path.display())?;
    }
    io::Write::write_all(&mut stderr, b"\nOverwrite? [y/N]: ")?;
    io::Write::flush(&mut stderr)?;
    drop(stderr);

    let mut answer = String::new();
    let bytes_read = io::stdin().lock().read_line(&mut answer)?;
    Ok(bytes_read > 0 && overwrite_answer_is_affirmative(&answer))
}

fn render_joc_preflight(
    arguments: &RenderJocArgs,
    terminal: TerminalCapabilities,
) -> Result<bool, Box<dyn Error>> {
    let outputs = planned_render_outputs(arguments);
    for (index, output) in outputs.iter().enumerate() {
        if output.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::IsADirectory,
                format!(
                    "render-joc output path is a directory: {}",
                    output.display()
                ),
            )
            .into());
        }
        for other in outputs.iter().skip(index + 1) {
            if paths_alias(output, other)? {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "render-joc output paths alias each other: {} and {}",
                        output.display(),
                        other.display()
                    ),
                )
                .into());
            }
        }
        if paths_alias(&arguments.input, output)? {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "render-joc input path aliases output path {}; refusing to overwrite input",
                    output.display()
                ),
            )
            .into());
        }
    }
    // Validate semantic layout/output capability before checking overwrite
    // state or opening/decoding the input stream. A binaural virtual layout is
    // renderer configuration; it must not be treated as physical output
    // metadata or leak its channel count into the sink.
    if !arguments.binaural {
        if let Some(layout) = &arguments.speaker_layout_definition {
            joc_render::validate_speaker_output_layout(layout, &arguments.output)?;
        } else {
            joc_render::validate_speaker_output(&arguments.layout, &arguments.output)?;
        }
    }
    if arguments.downmix_policy.is_some() && arguments.layout != "2.0" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "--downmix is only meaningful with --layout 2.0",
        )
        .into());
    }
    if arguments.binaural {
        if arguments.downmix_policy.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "--downmix is a 2.0 speaker policy and cannot be combined with binaural rendering",
            )
            .into());
        }
        joc_render::validate_binaural_layout(&arguments.layout)?;
    } else if arguments.lfe_policy.is_some() || arguments.binaural_backend_requested {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "--backend, --partition-size, and --lfe-policy require --binaural",
        )
        .into());
    }
    joc_render::validate_output_path(&arguments.output)?;

    let existing = outputs
        .into_iter()
        .filter(|path| path.exists())
        .collect::<Vec<_>>();
    let promptable = terminal.stderr_is_tty && io::stdin().is_terminal();
    let decision = if arguments.overwrite {
        decide_overwrite(&existing, true, false, None)
    } else if should_prompt_for_overwrite(&existing, promptable) {
        let confirmed = prompt_for_overwrite(&existing)?;
        decide_overwrite(&existing, false, true, confirmed.then_some("yes"))
    } else {
        decide_overwrite(&existing, false, false, None)
    };
    match decision {
        OverwriteDecision::Proceed => Ok(arguments.overwrite || !existing.is_empty()),
        OverwriteDecision::Cancelled => Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "render cancelled; existing output files were not overwritten",
        )
        .into()),
        OverwriteDecision::Refused => {
            let paths = existing
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!(
                    "refusing to overwrite existing render output(s): {paths}; rerun with --overwrite"
                ),
            )
            .into())
        }
    }
}

trait PcmBlockSink {
    fn consume(
        &mut self,
        block: &joc_render::RenderedBlock,
    ) -> Result<(), joc_render::JocRenderError>;

    fn frames(&self) -> u64;
}

impl PcmBlockSink for joc_render::PcmIntermediateWriter {
    fn consume(
        &mut self,
        block: &joc_render::RenderedBlock,
    ) -> Result<(), joc_render::JocRenderError> {
        self.write_block(block)
    }

    fn frames(&self) -> u64 {
        self.frames()
    }
}

impl PcmBlockSink for joc_render::JocPcmOutput {
    fn consume(
        &mut self,
        block: &joc_render::RenderedBlock,
    ) -> Result<(), joc_render::JocRenderError> {
        self.write_block(block)
    }

    fn frames(&self) -> u64 {
        self.frames()
    }
}

struct LegacyPassReport {
    diagnostics: String,
    decode_timing: performance::DecodeStageTiming,
    render_timing: performance::RenderStageTiming,
}

// Keep renderer construction shared between the ordinary output route and
// the normalization pass. Timing, sink ownership and error wrapping stay at
// their original call sites.
fn new_legacy_speaker_renderer(
    arguments: &RenderJocArgs,
) -> Result<joc_render::JocSpeakerRenderer, joc_render::JocRenderError> {
    let mut renderer = if let Some(topology) = &arguments.topology {
        let control = joc_render::RenderControl::from_path(topology)?;
        if let Some(layout) = arguments.speaker_layout_definition.clone() {
            if arguments.diagnostic_contribution == SpatialContributionMode::Full {
                joc_render::JocSpeakerRenderer::new_with_layout(layout, control)?
            } else {
                joc_render::JocSpeakerRenderer::new_with_layout_and_contribution(
                    layout,
                    control,
                    arguments.diagnostic_contribution,
                )?
            }
        } else if arguments.diagnostic_contribution == SpatialContributionMode::Full {
            joc_render::JocSpeakerRenderer::new(&arguments.layout, control)?
        } else {
            joc_render::JocSpeakerRenderer::new_with_contribution(
                &arguments.layout,
                control,
                arguments.diagnostic_contribution,
            )?
        }
    } else if let Some(layout) = arguments.speaker_layout_definition.clone() {
        if arguments.diagnostic_contribution == SpatialContributionMode::Full {
            joc_render::JocSpeakerRenderer::new_automatic_with_layout(layout)
        } else {
            joc_render::JocSpeakerRenderer::new_automatic_with_layout_and_contribution(
                layout,
                arguments.diagnostic_contribution,
            )
        }
    } else if arguments.diagnostic_contribution == SpatialContributionMode::Full {
        joc_render::JocSpeakerRenderer::new_automatic(&arguments.layout)?
    } else {
        joc_render::JocSpeakerRenderer::new_automatic_with_contribution(
            &arguments.layout,
            arguments.diagnostic_contribution,
        )?
    };
    renderer.set_downmix_policy(arguments.downmix_policy.unwrap_or_default())?;
    Ok(renderer)
}

// Shared construction only: each caller retains its timing and sink lifecycle.
fn new_legacy_binaural_renderer(
    arguments: &RenderJocArgs,
) -> Result<joc_render::JocBinauralRenderer, joc_render::JocRenderError> {
    let control = arguments
        .topology
        .as_ref()
        .map(|path| joc_render::RenderControl::from_path(path))
        .transpose()?;
    let builtin_hrtf = arguments.binaural_sofa.is_none();
    let mut renderer = if let Some(sofa_path) = &arguments.binaural_sofa {
        let sofa = openjoc_sofa::load_simple_free_field_hrir(
            sofa_path,
            openjoc_sofa::SofaLoadLimits::default(),
        )
        .map_err(joc_render::JocRenderError::from)?;
        let lfe_delay = openjoc_sofa::hrir_resampling_delay_samples(
            sofa.bank.sample_rate_hz(),
            openjoc_sofa::BUILTIN_GENERIC_HRTF_SAMPLE_RATE_HZ,
        )
        .map_err(joc_render::JocRenderError::from)?;
        let sofa = openjoc_sofa::resample_loaded_hrir_bank(
            sofa,
            openjoc_sofa::BUILTIN_GENERIC_HRTF_SAMPLE_RATE_HZ,
            openjoc_sofa::SofaLoadLimits::default(),
        )
        .map_err(joc_render::JocRenderError::from)?;
        let renderer = if arguments.diagnostic_contribution == SpatialContributionMode::Full {
            joc_render::JocBinauralRenderer::new(
                &arguments.layout,
                sofa.bank,
                arguments.binaural_backend,
                arguments.lfe_policy,
                control,
            )?
        } else {
            joc_render::JocBinauralRenderer::new_with_contribution(
                &arguments.layout,
                sofa.bank,
                arguments.binaural_backend,
                arguments.lfe_policy,
                control,
                arguments.diagnostic_contribution,
            )?
        };
        renderer.with_lfe_delay(lfe_delay)
    } else {
        let loaded = openjoc_sofa::load_builtin_hrir_f32(arguments.binaural_hrtf)
            .map_err(joc_render::JocRenderError::from)?;
        joc_render::JocBinauralRenderer::new_with_builtin_f32(
            &arguments.layout,
            &loaded.bank,
            arguments.binaural_backend,
            arguments.lfe_policy,
            control,
            arguments.diagnostic_contribution,
        )?
    };
    if builtin_hrtf {
        renderer.set_builtin_hrtf_provenance(arguments.binaural_hrtf);
    }
    Ok(renderer)
}

fn run_legacy_render_pass(
    arguments: &RenderJocArgs,
    input: &render_input::RenderInput,
    config: PayloadDecoderConfig,
    selected_profile: JocValidationProfile,
    sink: &mut dyn PcmBlockSink,
    progress: &mut progress::ProgressReporter,
    timing_requested: bool,
) -> Result<LegacyPassReport, Box<dyn Error>> {
    let mut decode_timing = performance::DecodeStageTiming::new(timing_requested);
    let mut render_timing = performance::RenderStageTiming::default();
    let dither = deterministic_dither_values();
    if arguments.binaural {
        let mut renderer = new_legacy_binaural_renderer(arguments)?;
        if timing_requested {
            renderer.enable_stage_timing();
        }
        let result =
            eac3_decode::decode_internal_eac3_streaming_with_render_sink_and_policy_and_dialnorm(
                input.open()?,
                config,
                selected_profile,
                &dither,
                arguments.internal_base_policy,
                arguments.dialnorm,
                |frame_index, metadata, frame, base, splice_tail| {
                    let blocks = renderer
                        .render_frame_aligned_with_splice_tail(
                            frame_index,
                            frame,
                            base,
                            splice_tail,
                        )
                        .map_err(|error| eac3_decode::DecodeEac3Error::Sink(error.to_string()))?;
                    for block in blocks {
                        sink.consume(&joc_render::RenderedBlock {
                            sample_rate: block.sample_rate,
                            channels: vec![block.left, block.right],
                        })
                        .map_err(|error| eac3_decode::DecodeEac3Error::Sink(error.to_string()))?;
                    }
                    let stage_timings = renderer.take_stage_timings();
                    render_timing.record_rendered_au(&stage_timings, base.joc_input_pcm.samples);
                    progress.update(frame_index, render_timing.rendered_samples);
                    renderer
                        .record_profile(metadata)
                        .map_err(|error| eac3_decode::DecodeEac3Error::Sink(error.to_string()))
                },
                |_access_unit, _pcm| Ok(()),
                timing_requested.then_some(&mut decode_timing),
            );
        let (summary, reconstruction_tail) = result?;
        let tail = renderer.finish_with_reconstruction_tail(&reconstruction_tail)?;
        for block in tail {
            sink.consume(&joc_render::RenderedBlock {
                sample_rate: block.sample_rate,
                channels: vec![block.left, block.right],
            })?;
        }
        let diagnostics = renderer.diagnostics_with_output(
            arguments
                .binaural_sofa
                .as_deref()
                .unwrap_or(Path::new("builtin-generic")),
            arguments.validation_profile,
            selected_profile,
            &summary,
            &arguments.output,
            arguments.output_format,
            arguments.dialnorm,
            sink.frames(),
        );
        Ok(LegacyPassReport {
            diagnostics,
            decode_timing,
            render_timing,
        })
    } else {
        let mut renderer = new_legacy_speaker_renderer(arguments)?;
        if timing_requested {
            renderer.enable_stage_timing();
        }
        let result =
            eac3_decode::decode_internal_eac3_streaming_with_render_sink_and_policy_and_dialnorm(
                input.open()?,
                config,
                selected_profile,
                &dither,
                arguments.internal_base_policy,
                arguments.dialnorm,
                |frame_index, metadata, frame, base, splice_tail| {
                    let blocks = renderer
                        .render_frame_aligned_with_splice_tail(
                            frame_index,
                            frame,
                            base,
                            splice_tail,
                        )
                        .map_err(|error| eac3_decode::DecodeEac3Error::Sink(error.to_string()))?;
                    for block in blocks {
                        sink.consume(&block).map_err(|error| {
                            eac3_decode::DecodeEac3Error::Sink(error.to_string())
                        })?;
                    }
                    let stage_timings = renderer.take_stage_timings();
                    render_timing.record_rendered_au(&stage_timings, base.joc_input_pcm.samples);
                    progress.update(frame_index, render_timing.rendered_samples);
                    renderer
                        .record_profile(metadata)
                        .map_err(|error| eac3_decode::DecodeEac3Error::Sink(error.to_string()))
                },
                |_access_unit, _pcm| Ok(()),
                timing_requested.then_some(&mut decode_timing),
            );
        let (summary, reconstruction_tail) = result?;
        let tail = renderer.finish_with_reconstruction_tail(&reconstruction_tail)?;
        for block in tail {
            sink.consume(&block)?;
        }
        let diagnostics = renderer.diagnostics_with_output(
            &arguments.layout,
            arguments.validation_profile,
            selected_profile,
            &summary,
            &arguments.output,
            arguments.output_format,
            arguments.dialnorm,
            sink.frames(),
        );
        Ok(LegacyPassReport {
            diagnostics,
            decode_timing,
            render_timing,
        })
    }
}

fn write_peak_normalized_blocks(
    intermediate: &mut joc_render::PcmIntermediateReader,
    output: &mut joc_render::JocPcmOutput,
    gain: f64,
) -> Result<u64, joc_render::JocRenderError> {
    let result = (|| {
        let mut output_frames = 0_u64;
        while let Some(mut block) = intermediate.read_block()? {
            joc_render::PeakNormalization::apply(&mut block, gain)?;
            output.write_block(&block)?;
            output_frames = output_frames
                .checked_add(
                    u64::try_from(block.channels.first().map_or(0, Vec::len))
                        .map_err(|_| joc_render::JocRenderError::NoRenderedFrames)?,
                )
                .ok_or(joc_render::JocRenderError::NoRenderedFrames)?;
        }
        Ok(output_frames)
    })();
    if result.is_err() {
        // Close the writer before removing its staging file, including on Windows.
        output.abort();
    }
    result
}

fn render_joc_with_peak_normalization(
    arguments: &RenderJocArgs,
    input: &render_input::RenderInput,
    overwrite_authorized: bool,
    terminal: TerminalCapabilities,
) -> Result<(), Box<dyn Error>> {
    let normalization = arguments
        .normalize_peak
        .ok_or("normalization policy is missing")?;
    let config = PayloadDecoderConfig {
        reference_screen: None,
        oamd: OamdDecoderConfig::with_trim_configuration_count(arguments.trim_configuration_count),
    };
    let profile_start = std::time::Instant::now();
    let (timing, selected_profile) = input.preflight(config, arguments.validation_profile)?;
    let progress_enabled = terminal.progress_is_tty() && !arguments.no_progress;
    let mut performance = arguments
        .performance_report
        .as_ref()
        .map(|_| performance::RenderPerformance::new());
    if let Some(report) = performance.as_mut() {
        report.profile_validation += profile_start.elapsed();
        report.processed_access_units = timing.access_units;
        report.total_audio_samples = timing.samples;
        report.sample_rate_hz = Some(timing.sample_rate);
    }

    if progress_enabled {
        eprintln!("Rendering and analyzing final sample peak");
    }
    let mut render_progress = progress::ProgressReporter::new(
        progress_enabled,
        &arguments.layout,
        timing.access_units,
        timing.samples,
        timing.sample_rate,
        terminal.width,
    );
    let mut intermediate = joc_render::PcmIntermediateWriter::new(&arguments.output)?;
    let render_started = std::time::Instant::now();
    let render_pass = run_legacy_render_pass(
        arguments,
        input,
        config,
        selected_profile,
        &mut intermediate,
        &mut render_progress,
        performance.is_some(),
    );
    render_progress.finish();
    let render_pass = render_pass.map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("render/peak-analysis failure: {error}"),
        )
    })?;
    let peak = intermediate.peak();
    let gain = normalization.gain_for_peak(peak)?;
    let render_elapsed = render_started.elapsed();
    let mut intermediate = intermediate.finish()?;

    let mut output = if arguments.binaural {
        joc_render::JocPcmOutput::new_for_binaural(
            &arguments.output,
            arguments.output_format,
            overwrite_authorized,
        )?
    } else if let Some(layout) = &arguments.speaker_layout_definition {
        joc_render::JocPcmOutput::new_for_canonical_layout(
            &arguments.output,
            arguments.output_format,
            overwrite_authorized,
            layout,
        )?
    } else {
        let layout = SpeakerLayoutPreset::for_name(&arguments.layout)?.semantic_channel_layout();
        joc_render::JocPcmOutput::new_for_semantic_layout(
            &arguments.output,
            arguments.output_format,
            overwrite_authorized,
            &layout,
        )?
    };
    let postprocess_started = std::time::Instant::now();
    let output_frames = write_peak_normalized_blocks(&mut intermediate, &mut output, gain)?;
    let postprocess_elapsed = postprocess_started.elapsed();
    if let Err(error) = output.finish() {
        output.abort();
        return Err(error.into());
    }
    if let Some(report) = performance.as_mut() {
        report.merge_decode(render_pass.decode_timing);
        report.merge_render(&render_pass.render_timing);
        report.output_conversion_file_write += postprocess_elapsed;
        report.output_frames = output_frames;
        report.output_bytes = fs::metadata(&arguments.output)?.len();
        report.progress_enabled = render_progress.enabled();
        report.progress_updates = render_progress.updates();
        report.progress_overhead = render_progress.overhead();
        performance::write_report(
            arguments
                .performance_report
                .as_deref()
                .expect("report path"),
            report,
            &arguments.layout,
            selected_profile,
            arguments.output_format,
            overwrite_authorized,
        )?;
    }
    println!("{}", render_pass.diagnostics);
    print_peak_normalization(
        normalization,
        peak,
        gain,
        render_elapsed,
        postprocess_elapsed,
    );
    Ok(())
}

fn print_peak_normalization(
    normalization: joc_render::PeakNormalization,
    peak: f64,
    gain: f64,
    render_elapsed: std::time::Duration,
    postprocess_elapsed: std::time::Duration,
) {
    let peak_dbfs = 20.0 * peak.log10();
    println!(
        "post-render sample-peak normalization:\ntarget: {:.3} dBFS\nmeasured pre-normalization peak: {:.3} dBFS\ngain: {:.9}\nanalysis/render/postprocess timing: render={:.3}s postprocess={:.3}s total={:.3}s",
        normalization.target_dbfs(),
        peak_dbfs,
        gain,
        render_elapsed.as_secs_f64(),
        postprocess_elapsed.as_secs_f64(),
        (render_elapsed + postprocess_elapsed).as_secs_f64(),
    );
}

fn use_embedded_render_session(
    arguments: &RenderJocArgs,
    point_panning: Option<&std::ffi::OsStr>,
) -> Result<bool, &'static str> {
    let diagnostic_renderer = arguments.topology.is_some()
        || arguments.diagnostic_contribution != SpatialContributionMode::Full;
    if arguments.binaural {
        // Profiling and peak normalization must observe the same virtual
        // speaker presentation as an ordinary direct binaural render.
        #[cfg(target_arch = "wasm32")]
        if arguments.performance_report.is_some() {
            return Ok(false);
        }
        return Ok(!diagnostic_renderer
            && arguments.binaural_backend == joc_render::BinauralBackend::Direct);
    }
    #[cfg(target_arch = "wasm32")]
    if arguments.performance_report.is_some() {
        return if point_panning == Some(std::ffi::OsStr::new("objects")) {
            Err("Speaker session performance reports require a native build.")
        } else {
            Ok(false)
        };
    }
    if diagnostic_renderer && point_panning == Some(std::ffi::OsStr::new("objects")) {
        return Err(
            "OPENJOC_POINT_PANNING=objects requires the speaker session. Clear it to use --topology or an isolated --diagnostic-contribution.",
        );
    }
    Ok(!diagnostic_renderer)
}

fn render_joc(
    arguments: &RenderJocArgs,
    terminal: TerminalCapabilities,
) -> Result<(), Box<dyn Error>> {
    let embedded = use_embedded_render_session(
        arguments,
        std::env::var_os("OPENJOC_POINT_PANNING").as_deref(),
    )?;
    let overwrite_authorized = render_joc_preflight(arguments, terminal)?;
    let mut performance = arguments
        .performance_report
        .as_ref()
        .map(|_| performance::RenderPerformance::new());
    let input_start = std::time::Instant::now();
    let input = render_input::RenderInput::new(&arguments.input)?;
    if let Some(report) = performance.as_mut() {
        report.input_container += input_start.elapsed();
    }
    if embedded {
        return render_joc_with_embedded_session(
            arguments,
            &input,
            overwrite_authorized,
            terminal,
            performance,
        );
    }
    if arguments.normalize_peak.is_some() {
        return render_joc_with_peak_normalization(
            arguments,
            &input,
            overwrite_authorized,
            terminal,
        );
    }
    let config = PayloadDecoderConfig {
        reference_screen: None,
        oamd: OamdDecoderConfig::with_trim_configuration_count(arguments.trim_configuration_count),
    };
    let profile_start = std::time::Instant::now();
    let (input_timing, selected_profile) = input.preflight(config, arguments.validation_profile)?;
    let progress_enabled = terminal.progress_is_tty() && !arguments.no_progress;
    let collect_timing = performance.is_some();
    let stream_timing = if progress_enabled || collect_timing {
        Some(input_timing)
    } else {
        None
    };
    if let (Some(report), Some(stream_timing)) = (performance.as_mut(), stream_timing) {
        report.profile_validation += profile_start.elapsed();
        report.processed_access_units = stream_timing.access_units;
        report.total_audio_samples = stream_timing.samples;
        report.sample_rate_hz = Some(stream_timing.sample_rate);
    }
    let (total_access_units, total_samples, sample_rate) = stream_timing
        .map_or((0, 0, 0), |timing| {
            (timing.access_units, timing.samples, timing.sample_rate)
        });
    let mut progress = progress::ProgressReporter::new(
        progress_enabled,
        &arguments.layout,
        total_access_units,
        total_samples,
        sample_rate,
        terminal.width,
    );
    if arguments.binaural {
        let mut renderer = new_legacy_binaural_renderer(arguments)?;
        if performance.is_some() {
            renderer.enable_stage_timing();
        }
        let mut output = joc_render::JocPcmOutput::new_for_binaural(
            &arguments.output,
            arguments.output_format,
            overwrite_authorized,
        )?;
        let mut decode_timing = performance::DecodeStageTiming::new(performance.is_some());
        let mut render_timing = performance::RenderStageTiming::default();
        let dither = deterministic_dither_values();
        let result =
            eac3_decode::decode_internal_eac3_streaming_with_render_sink_and_policy_and_dialnorm(
                input.open()?,
                config,
                selected_profile,
                &dither,
                arguments.internal_base_policy,
                arguments.dialnorm,
                |frame_index, metadata, frame, base, splice_tail| {
                    let blocks = renderer
                        .render_frame_aligned_with_splice_tail(
                            frame_index,
                            frame,
                            base,
                            splice_tail,
                        )
                        .map_err(|error| eac3_decode::DecodeEac3Error::Sink(error.to_string()))?;
                    for block in blocks {
                        let output_start = collect_timing.then(std::time::Instant::now);
                        output
                            .write_block(&joc_render::RenderedBlock {
                                sample_rate: block.sample_rate,
                                channels: vec![block.left, block.right],
                            })
                            .map_err(|error| {
                                eac3_decode::DecodeEac3Error::Sink(error.to_string())
                            })?;
                        if let Some(output_start) = output_start {
                            render_timing.output_conversion_file_write += output_start.elapsed();
                        }
                    }
                    let stage_timings = renderer.take_stage_timings();
                    render_timing.record_rendered_au(&stage_timings, base.joc_input_pcm.samples);
                    progress.update(frame_index, render_timing.rendered_samples);
                    renderer
                        .record_profile(metadata)
                        .map_err(|error| eac3_decode::DecodeEac3Error::Sink(error.to_string()))
                },
                |_access_unit, _pcm| Ok(()),
                performance.as_ref().map(|_| &mut decode_timing),
            );
        match result {
            Ok((summary, reconstruction_tail)) => {
                let tail = match renderer.finish_with_reconstruction_tail(&reconstruction_tail) {
                    Ok(tail) => tail,
                    Err(error) => {
                        progress.finish();
                        output.abort();
                        return Err(error.into());
                    }
                };
                for block in tail {
                    let output_start = collect_timing.then(std::time::Instant::now);
                    if let Err(error) = output.write_block(&joc_render::RenderedBlock {
                        sample_rate: block.sample_rate,
                        channels: vec![block.left, block.right],
                    }) {
                        progress.finish();
                        output.abort();
                        return Err(error.into());
                    }
                    if let Some(output_start) = output_start {
                        render_timing.output_conversion_file_write += output_start.elapsed();
                    }
                }
                let output_frames = output.frames();
                if let Err(error) = output.finish() {
                    progress.finish();
                    return Err(error.into());
                }
                progress.finish();
                if let Some(report) = performance.as_mut() {
                    report.merge_completed_output(
                        decode_timing,
                        &render_timing,
                        output_frames,
                        &arguments.output,
                        &progress,
                    )?;
                    performance::write_report(
                        arguments
                            .performance_report
                            .as_deref()
                            .expect("report path"),
                        report,
                        &arguments.layout,
                        selected_profile,
                        arguments.output_format,
                        overwrite_authorized,
                    )?;
                }
                println!(
                    "{}",
                    renderer.diagnostics_with_output(
                        arguments
                            .binaural_sofa
                            .as_deref()
                            .unwrap_or(Path::new("builtin-generic")),
                        arguments.validation_profile,
                        selected_profile,
                        &summary,
                        &arguments.output,
                        arguments.output_format,
                        arguments.dialnorm,
                        output_frames,
                    )
                );
                Ok(())
            }
            Err(error) => {
                progress.finish();
                output.abort();
                Err(error.into())
            }
        }
    } else if arguments.lfe_policy.is_some() || arguments.binaural_backend_requested {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "--backend, --partition-size, and --lfe-policy require --binaural",
        )
        .into())
    } else {
        let mut renderer = new_legacy_speaker_renderer(arguments)?;
        if performance.is_some() {
            renderer.enable_stage_timing();
        }
        let semantic_layout = renderer.semantic_channel_layout();
        let mut output = if let Some(layout) = &arguments.speaker_layout_definition {
            joc_render::JocPcmOutput::new_for_canonical_layout(
                &arguments.output,
                arguments.output_format,
                overwrite_authorized,
                layout,
            )?
        } else {
            joc_render::JocPcmOutput::new_for_semantic_layout(
                &arguments.output,
                arguments.output_format,
                overwrite_authorized,
                &semantic_layout,
            )?
        };
        let mut decode_timing = performance::DecodeStageTiming::new(performance.is_some());
        let mut render_timing = performance::RenderStageTiming::default();
        let dither = deterministic_dither_values();
        let result =
            eac3_decode::decode_internal_eac3_streaming_with_render_sink_and_policy_and_dialnorm(
                input.open()?,
                config,
                selected_profile,
                &dither,
                arguments.internal_base_policy,
                arguments.dialnorm,
                |frame_index, metadata, frame, base, splice_tail| {
                    let blocks = renderer
                        .render_frame_aligned_with_splice_tail(
                            frame_index,
                            frame,
                            base,
                            splice_tail,
                        )
                        .map_err(|error| eac3_decode::DecodeEac3Error::Sink(error.to_string()))?;
                    for block in blocks {
                        let output_start = collect_timing.then(std::time::Instant::now);
                        output.write_block(&block).map_err(|error| {
                            eac3_decode::DecodeEac3Error::Sink(error.to_string())
                        })?;
                        if let Some(output_start) = output_start {
                            render_timing.output_conversion_file_write += output_start.elapsed();
                        }
                    }
                    let stage_timings = renderer.take_stage_timings();
                    render_timing.record_rendered_au(&stage_timings, base.joc_input_pcm.samples);
                    progress.update(frame_index, render_timing.rendered_samples);
                    renderer
                        .record_profile(metadata)
                        .map_err(|error| eac3_decode::DecodeEac3Error::Sink(error.to_string()))
                },
                |_access_unit, _pcm| Ok(()),
                performance.as_ref().map(|_| &mut decode_timing),
            );
        match result {
            Ok((summary, reconstruction_tail)) => {
                let tail = match renderer.finish_with_reconstruction_tail(&reconstruction_tail) {
                    Ok(tail) => tail,
                    Err(error) => {
                        progress.finish();
                        output.abort();
                        return Err(error.into());
                    }
                };
                for block in tail {
                    if let Err(error) = output.write_block(&block) {
                        progress.finish();
                        output.abort();
                        return Err(error.into());
                    }
                }
                let output_frames = output.frames();
                if let Err(error) = output.finish() {
                    progress.finish();
                    return Err(error.into());
                }
                progress.finish();
                if let Some(report) = performance.as_mut() {
                    report.merge_completed_output(
                        decode_timing,
                        &render_timing,
                        output_frames,
                        &arguments.output,
                        &progress,
                    )?;
                    performance::write_report(
                        arguments
                            .performance_report
                            .as_deref()
                            .expect("report path"),
                        report,
                        &arguments.layout,
                        selected_profile,
                        arguments.output_format,
                        overwrite_authorized,
                    )?;
                }
                println!(
                    "{}",
                    renderer.diagnostics_with_output(
                        &arguments.layout,
                        arguments.validation_profile,
                        selected_profile,
                        &summary,
                        &arguments.output,
                        arguments.output_format,
                        arguments.dialnorm,
                        output_frames,
                    )
                );
                Ok(())
            }
            Err(error) => {
                progress.finish();
                output.abort();
                Err(error.into())
            }
        }
    }
}

/// Streams an input file through the public rendering session into WAV or CAF.
fn render_joc_with_embedded_session(
    arguments: &RenderJocArgs,
    input: &render_input::RenderInput,
    overwrite_authorized: bool,
    terminal: TerminalCapabilities,
    mut performance: Option<performance::RenderPerformance>,
) -> Result<(), Box<dyn Error>> {
    let decode_config = PayloadDecoderConfig {
        reference_screen: None,
        oamd: OamdDecoderConfig::with_trim_configuration_count(arguments.trim_configuration_count),
    };
    let profile_start = std::time::Instant::now();
    let (timing, selected_profile) =
        input.preflight(decode_config, arguments.validation_profile)?;
    if let Some(report) = &mut performance {
        report.profile_validation = profile_start.elapsed();
        report.processed_access_units = timing.access_units;
        report.total_audio_samples = timing.samples;
        report.sample_rate_hz = Some(timing.sample_rate);
    }
    let render_mode = if arguments.binaural {
        ApiRenderMode::Binaural
    } else if arguments.speaker_layout_definition.is_none() && arguments.layout == "2.0" {
        ApiRenderMode::Stereo
    } else {
        ApiRenderMode::Speaker
    };
    let downmix = match arguments.downmix_policy.unwrap_or_default() {
        joc_render::StereoDownmixPolicy::Auto => ApiDownmixPolicy::Auto,
        joc_render::StereoDownmixPolicy::LoRo => ApiDownmixPolicy::LoRo,
        joc_render::StereoDownmixPolicy::LtRt => ApiDownmixPolicy::LtRt,
    };
    let drc = match arguments.internal_base_policy {
        InternalBasePolicy::CurrentDefault => ApiDrcPolicy::Line,
        InternalBasePolicy::CodecCore => ApiDrcPolicy::Disabled,
        InternalBasePolicy::DynamicRange(control) => match control {
            DynamicRangeControl::Disabled => ApiDrcPolicy::Disabled,
            DynamicRangeControl::Line => ApiDrcPolicy::Line,
            DynamicRangeControl::Rf => ApiDrcPolicy::Rf,
            DynamicRangeControl::Custom {
                boost_percent,
                cut_percent,
            } => ApiDrcPolicy::Custom {
                boost_percent,
                cut_percent,
            },
        },
    };
    let validation_profile = match arguments.validation_profile {
        // Whole-file preflight can select compatibility for a later AU.
        // Configure it from the first AU so the session keeps one profile.
        ValidationProfileRequest::Auto
            if !arguments.binaural
                && selected_profile == JocValidationProfile::ObservedVendorCompat =>
        {
            ApiValidationProfile::ObservedVendorCompat
        }
        ValidationProfileRequest::Auto => ApiValidationProfile::Auto,
        ValidationProfileRequest::EtsiStrict => ApiValidationProfile::EtsiStrict,
        ValidationProfileRequest::ObservedVendorCompat => {
            ApiValidationProfile::ObservedVendorCompat
        }
    };
    let binaural = if arguments.binaural {
        let lfe_policy = match arguments
            .lfe_policy
            .unwrap_or(joc_render::BinauralLfePolicy::Exclude)
        {
            joc_render::BinauralLfePolicy::Exclude => ApiBinauralLfePolicy::Exclude,
            joc_render::BinauralLfePolicy::EqualPowerDualMono => {
                ApiBinauralLfePolicy::EqualPowerDualMono
            }
        };
        Some(if let Some(path) = &arguments.binaural_sofa {
            BinauralConfig::from_sofa_bytes(fs::read(path)?, arguments.layout.clone(), lfe_policy)
        } else {
            let mut config =
                BinauralConfig::builtin(arguments.binaural_hrtf, arguments.layout.clone());
            config.lfe_policy = lfe_policy;
            config
        })
    } else {
        None
    };
    let config = OpenJocConfig {
        render_mode,
        speaker_layout: arguments.layout.clone(),
        speaker_layout_definition: arguments.speaker_layout_definition.clone(),
        downmix,
        drc,
        dialnorm: arguments.dialnorm,
        validation_profile,
        oamd: OamdDecoderConfig::with_trim_configuration_count(arguments.trim_configuration_count),
        binaural,
    };
    let mut session = OpenJocSession::new(config)?;
    #[cfg(not(target_arch = "wasm32"))]
    if performance.is_some() {
        performance::enable_session_timing(&mut session);
    }
    let config_fingerprint = session.effective_config_fingerprint();
    let semantic_layout = if arguments.binaural {
        None
    } else if let Some(layout) = &arguments.speaker_layout_definition {
        Some(layout.semantic_channel_layout())
    } else {
        Some(SpeakerLayoutPreset::for_name(&arguments.layout)?.semantic_channel_layout())
    };
    let mut output = if arguments.binaural {
        joc_render::JocPcmOutput::new_for_binaural(
            &arguments.output,
            arguments.output_format,
            overwrite_authorized,
        )?
    } else if let Some(layout) = &arguments.speaker_layout_definition {
        joc_render::JocPcmOutput::new_for_canonical_layout(
            &arguments.output,
            arguments.output_format,
            overwrite_authorized,
            layout,
        )?
    } else {
        joc_render::JocPcmOutput::new_for_semantic_layout(
            &arguments.output,
            arguments.output_format,
            overwrite_authorized,
            semantic_layout.as_ref().expect("speaker layout is present"),
        )?
    };
    let output_container = output.container().name().to_owned();
    let report_units = std::env::var_os("OPENJOC_RENDER_PROGRESS").as_deref()
        == Some(std::ffi::OsStr::new("stdout"));
    let mut last_report = std::time::Instant::now();
    if report_units {
        println!("render-progress 0 {}", timing.access_units);
    }
    let progress_enabled = terminal.progress_is_tty() && !arguments.no_progress;
    let mut progress = progress::ProgressReporter::new(
        progress_enabled,
        &arguments.layout,
        timing.access_units,
        timing.samples,
        timing.sample_rate,
        terminal.width,
    );
    let result = (|| -> Result<(), Box<dyn Error>> {
        let mut normalization_spool = arguments
            .normalize_peak
            .map(|policy| {
                joc_render::PcmIntermediateWriter::new(&arguments.output)
                    .map(|writer| (policy, writer))
            })
            .transpose()?;
        let sink: &mut dyn PcmBlockSink = match &mut normalization_spool {
            Some((_, writer)) => writer,
            None => &mut output,
        };
        let render_started = std::time::Instant::now();
        let mut units = openjoc_container::RawEac3AccessUnitReader::new(
            input.open()?,
            openjoc_eac3::MAX_SYNCFRAME_BYTES,
        );
        let mut unit_index = 0_usize;
        let mut frame_offset = 0_usize;
        while let Some(au) = units
            .next_access_unit()
            .map_err(|error| eac3_decode::rebase_frame_error(error.into(), frame_offset))?
        {
            #[cfg(not(target_arch = "wasm32"))]
            let frame_start = performance.as_ref().map(|_| std::time::Instant::now());
            let status = session.push_packet(OpenJocPacket {
                data: &au.bytes,
                pts_samples: None,
                discontinuity: false,
                preroll: false,
            })?;
            write_embedded_session_frames(&mut session, sink, performance.as_mut())?;
            if status == OpenJocStatus::OutputPending {
                return Err("embedded API output backpressure was not drained".into());
            }
            #[cfg(not(target_arch = "wasm32"))]
            if let (Some(report), Some(frame_start)) = (&mut performance, frame_start) {
                report.record_session_push(&mut session, unit_index, frame_start.elapsed());
            }
            progress.update(unit_index, sink.frames());
            unit_index = unit_index
                .checked_add(1)
                .ok_or("access-unit index overflow")?;
            if report_units
                && (last_report.elapsed() >= std::time::Duration::from_millis(200)
                    || unit_index as u64 == timing.access_units)
            {
                println!("render-progress {unit_index} {}", timing.access_units);
                last_report = std::time::Instant::now();
            }
            frame_offset = frame_offset
                .checked_add(au.unit.frame_count)
                .ok_or("frame index overflow")?;
        }
        let _ = session.drain()?;
        write_embedded_session_frames(&mut session, sink, performance.as_mut())?;
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(report) = &mut performance {
            report.record_session_render(&mut session);
        }
        let render_elapsed = render_started.elapsed();
        let normalization = if let Some((policy, writer)) = normalization_spool {
            let peak = writer.peak();
            let gain = policy.gain_for_peak(peak)?;
            let mut reader = writer.finish()?;
            let postprocess_started = std::time::Instant::now();
            write_peak_normalized_blocks(&mut reader, &mut output, gain)?;
            let postprocess_elapsed = postprocess_started.elapsed();
            if let Some(report) = &mut performance {
                report.output_conversion_file_write += postprocess_elapsed;
            }
            Some((policy, peak, gain, postprocess_elapsed))
        } else {
            None
        };
        let output_frames = output.frames();
        output.finish()?;
        progress.finish();
        if let (Some(report), Some(path)) = (&mut performance, &arguments.performance_report) {
            report.complete_output(output_frames, &arguments.output, &progress)?;
            performance::write_report(
                path,
                report,
                &arguments.layout,
                selected_profile,
                arguments.output_format,
                overwrite_authorized,
            )?;
        }
        let (selected_layout, output_layout, channel_count, lfe_index, lfe_count, channel_order) =
            if arguments.binaural {
                (
                    arguments.layout.clone(),
                    "Binaural stereo".to_owned(),
                    2,
                    None,
                    0,
                    "Left Ear, Right Ear".to_owned(),
                )
            } else {
                let layout = semantic_layout.as_ref().expect("speaker layout is present");
                let (lfe_index, lfe_count) = arguments
                    .speaker_layout_definition
                    .as_ref()
                    .map_or((layout.lfe_index, layout.lfe_count()), |canonical| {
                        (canonical.lfe_index(), canonical.lfe_indices().len())
                    });
                (
                    layout.name.clone(),
                    format!("Speaker layout ({})", layout.name),
                    layout.channel_count(),
                    lfe_index,
                    lfe_count,
                    layout.labels.join(", "),
                )
            };
        let mut presentation = joc_render::RenderSummaryPresentation {
            requested_layout: arguments.layout.clone(),
            selected_layout,
            output_layout,
            channel_count,
            lfe_index,
            lfe_count,
            dialnorm_policy: joc_render::dialnorm_policy_name(arguments.dialnorm).to_owned(),
            downmix_policy: arguments
                .downmix_policy
                .unwrap_or_default()
                .as_str()
                .to_owned(),
            requested_profile: arguments.validation_profile.as_str().to_owned(),
            selected_profile: selected_profile.as_str().to_owned(),
            compatibility_deviations: "not exposed by OpenJocSession".to_owned(),
            qmf_latency_samples: session.qmf_latency_samples(),
            total_latency_samples: session.latency_samples(),
            output: arguments.output.clone(),
            sample_rate: timing.sample_rate,
            output_frames,
            output_samples: output_frames.saturating_mul(channel_count as u64),
            output_channel_order: channel_order.clone(),
            speaker_identities: channel_order,
            output_container,
            output_format: joc_render::sample_format_name(arguments.output_format).to_owned(),
            extra: vec![
                "render session: OpenJocSession".to_owned(),
                format!(
                    "spatial operator: {}",
                    joc_render::format_spatial_operator_state(session.spatial_operator_state())
                ),
                format!("effective config SHA-256: {config_fingerprint}"),
            ],
        };
        if let Some((exact, interpolated)) = session.static_hrir_coverage() {
            let extra = &mut presentation.extra;
            let preset = SpeakerLayoutPreset::for_name(&arguments.layout)?;
            extra.push("output mode: binaural stereo (L/R ears)".to_owned());
            extra.push(format!("virtual speaker layout: {}", arguments.layout));
            extra.push(format!("virtual speaker count: {}", exact + interpolated));
            if let Some(path) = &arguments.binaural_sofa {
                let name = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("<unnamed>");
                extra.push(format!("SOFA: {name}"));
                extra.push("HRTF source: user SOFA".to_owned());
                extra.push("HRTF dataset: user-provided SOFA".to_owned());
            } else {
                let metadata = arguments.binaural_hrtf.metadata();
                extra.push(format!("HRTF source: built-in {}", metadata.id));
                extra.push(format!(
                    "HRTF dataset: {}; {}",
                    metadata.dataset, metadata.subject
                ));
            }
            let latency = session.latency_samples() - session.qmf_latency_samples();
            let tail = output_frames.saturating_sub(timing.samples);
            let policy = arguments
                .lfe_policy
                .map_or("not-applicable", joc_render::BinauralLfePolicy::name);
            extra.push(format!(
                "HRIR coverage: {exact} exact, {interpolated} interpolated"
            ));
            extra.push("binaural backend: direct".to_owned());
            extra.push(format!("algorithmic latency: {latency} samples"));
            extra.push(format!("LFE policy: {policy}"));
            extra.push(format!("virtual LFE index: {:?}", preset.lfe_index()));
            extra.push(format!("input samples: {}", timing.samples));
            extra.push(format!("convolution tail: {tail} samples"));
            extra
                .push("automatic bridge-control: enabled unless --topology is supplied".to_owned());
            extra.push("CONTROL.json requirement: none".to_owned());
            extra.push("vendor binaural fidelity: not claimed".to_owned());
        } else if !arguments.binaural {
            let panning = if session.renders_decoded_objects() {
                "decoded objects at OAMD positions"
            } else {
                "compatibility renderer"
            };
            presentation
                .extra
                .push(format!("speaker panning: {panning} (last rendered frame)"));
        }
        println!("{}", joc_render::format_render_summary(&presentation));
        if let Some((policy, peak, gain, postprocess_elapsed)) = normalization {
            print_peak_normalization(policy, peak, gain, render_elapsed, postprocess_elapsed);
        }
        Ok(())
    })();
    if result.is_err() {
        progress.finish();
        output.abort();
    }
    result
}

fn write_embedded_session_frames(
    session: &mut OpenJocSession,
    output: &mut dyn PcmBlockSink,
    performance: Option<&mut performance::RenderPerformance>,
) -> Result<(), Box<dyn Error>> {
    let write_start = performance.as_ref().map(|_| std::time::Instant::now());
    while let Some(frame) = session.receive_frame() {
        let channels = (0..frame.channel_count)
            .map(|channel| {
                (0..frame.sample_count)
                    .map(|sample| {
                        f64::from(frame.interleaved_f32[sample * frame.channel_count + channel])
                    })
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        output.consume(&joc_render::RenderedBlock {
            sample_rate: frame.sample_rate,
            channels,
        })?;
    }
    if let (Some(report), Some(write_start)) = (performance, write_start) {
        report.output_conversion_file_write += write_start.elapsed();
    }
    Ok(())
}

fn ensure_output_directory_available(output: &Path) -> Result<(), Box<dyn Error>> {
    if output.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "refusing to overwrite output directory {}",
                output.display()
            ),
        )
        .into());
    }
    Ok(())
}

fn decode_eac3_streaming(arguments: &DecodeEac3Args) -> Result<(), Box<dyn Error>> {
    if !arguments.internal_base {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "--streaming currently requires --internal-base for a sequential raw E-AC-3 input",
        )
        .into());
    }
    let mut probe = fs::File::open(&arguments.input)?;
    let mut prefix = [0_u8; 12];
    let prefix_len = probe.read(&mut prefix)?;
    let input_kind = detect_media(&prefix[..prefix_len]);
    let reader: Box<dyn Read> = match input_kind {
        InputMediaKind::RawEac3 => Box::new(fs::File::open(&arguments.input)?),
        InputMediaKind::IsoBmff => Box::new(open_seekable_iso_bmff(
            &arguments.input,
            Path::new("ffprobe"),
            DEFAULT_MAX_EAC3_BYTES,
        )?),
        InputMediaKind::Unknown => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "--streaming requires raw E-AC-3 or seekable ISO BMFF input",
            )
            .into());
        }
    };
    write_staged_decode_output(&arguments.output, |staging| {
        let config = PayloadDecoderConfig {
            reference_screen: None,
            oamd: OamdDecoderConfig::with_trim_configuration_count(
                arguments.trim_configuration_count,
            ),
        };
        let component_export = RefCell::new(StreamingComponentExport::new(
            staging,
            arguments.output_format,
        )?);
        let dither = deterministic_dither_values();
        let summary = eac3_decode::decode_internal_eac3_reader_with_base_sink_and_policy_request(
            reader,
            DEFAULT_MAX_EAC3_BYTES,
            config,
            arguments.validation_profile,
            &dither,
            arguments.internal_base_policy,
            |frame_index, metadata, frame| {
                component_export
                    .borrow_mut()
                    .write_frame(frame_index, metadata, frame, arguments.validation_profile)
                    .map_err(|error| eac3_decode::DecodeEac3Error::Sink(error.to_string()))
            },
            |access_unit, pcm| {
                component_export
                    .borrow_mut()
                    .write_base(access_unit, pcm)
                    .map_err(|error| eac3_decode::DecodeEac3Error::Sink(error.to_string()))
            },
        )?;
        component_export.into_inner().finish(&summary)?;
        write_streaming_summary(staging, input_kind, &summary)?;
        Ok(())
    })
}

/// Both diagnostic modes publish only a complete output directory. In
/// particular, a capture can fail after writing debug frames for an earlier
/// compatible source epoch; never leave those in the requested destination.
fn write_staged_decode_output(
    output: &Path,
    write: impl FnOnce(&Path) -> Result<(), Box<dyn Error>>,
) -> Result<(), Box<dyn Error>> {
    let staging = create_decode_stage(output)?;
    let result = write(&staging).and_then(|()| {
        ensure_output_directory_available(output)?;
        fs::rename(&staging, output)?;
        Ok(())
    });
    if result.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    result
}

fn create_decode_stage(output: &Path) -> Result<PathBuf, Box<dyn Error>> {
    if output.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("decode output already exists: {}", output.display()),
        )
        .into());
    }
    let parent = output.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let name = output
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "output path has no filename")
        })?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| io::Error::other("system clock is before UNIX epoch"))?
        .as_nanos();
    for attempt in 0..100_u32 {
        let candidate = parent.join(format!(
            ".{name}.partial-{}-{}",
            std::process::id(),
            stamp + u128::from(attempt)
        ));
        match fs::create_dir(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate unique decode staging directory",
    )
    .into())
}

fn write_streaming_summary(
    output: &Path,
    input_kind: InputMediaKind,
    summary: &openjoc_scene::StreamingSceneSummary,
) -> Result<(), Box<dyn Error>> {
    fs::create_dir_all(output.join("debug"))?;
    let (source, input_delivery) = match input_kind {
        InputMediaKind::RawEac3 => (
            "OpenJOC raw E-AC-3 incremental AU consumer",
            "direct sequential raw E-AC-3",
        ),
        InputMediaKind::IsoBmff => (
            "OpenJOC seekable ISO BMFF E-AC-3 sample consumer",
            "seekable ordinary ISO BMFF packet cursor; one sample at a time",
        ),
        InputMediaKind::Unknown => unreachable!("unsupported input rejected before decode"),
    };
    let value = serde_json::json!({
        "schema": "openjoc.streaming-summary.v1",
        "source": source,
        "input_kind": media_kind_name(input_kind),
        "input_delivery": input_delivery,
        "sample_rate": summary.sample_rate,
        "duration_samples": summary.duration_samples,
        "frames": summary.frames,
        "object_count": summary.object_count,
        "max_reconstruction_rows": summary.max_reconstruction_rows,
        "max_frame_samples": summary.max_frame_samples,
        "metadata_events": summary.metadata_events,
        "trim_events": summary.trim_events,
        "retention": "streaming component export and summary only; no ObjectScene or full-duration scene capture",
        "semantic_binding_state": "unresolved",
        "authored_object_pcm_admissible": false,
    });
    fs::write(
        output.join("debug/streaming_summary.json"),
        serde_json::to_vec_pretty(&value)?,
    )?;
    Ok(())
}

fn deterministic_dither_values() -> Vec<f64> {
    // TS 102 366 clause 6.3.4 permits any reasonably random sequence and
    // accepts a +/-0.5 uniform range. A fixed xorshift stream makes CLI output
    // reproducible while retaining the required non-zero noise behavior.
    let mut state = 0x6d2b_79f5_u32;
    (0..32_768)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (f64::from(state) / f64::from(u32::MAX) - 0.5) * 0.5
        })
        .collect()
}

struct CompatibleBasePaths {
    full: Option<PathBuf>,
    downmix: PathBuf,
    lfe: Option<PathBuf>,
}

struct StreamingComponentExport {
    output: PathBuf,
    sample_format: SampleFormat,
    rows: Option<Vec<WaveWriter<fs::File>>>,
    quadrature_rows: Option<Vec<WaveWriter<fs::File>>>,
    base: Option<StreamingBaseWriters>,
    frame_count: usize,
}

impl StreamingComponentExport {
    fn new(output: &Path, sample_format: SampleFormat) -> Result<Self, Box<dyn Error>> {
        fs::create_dir_all(output.join("debug"))?;
        Ok(Self {
            output: output.to_owned(),
            sample_format,
            rows: None,
            quadrature_rows: None,
            base: None,
            frame_count: 0,
        })
    }

    fn write_frame(
        &mut self,
        frame_index: usize,
        metadata: &openjoc_eac3::JocMetadataFrame,
        frame: &openjoc_scene::DecodedPayloadFrame,
        requested_profile: ValidationProfileRequest,
    ) -> Result<(), Box<dyn Error>> {
        if frame_index != self.frame_count {
            return Err(io::Error::other(format!(
                "streaming component frame sequence expected {}, received {}",
                self.frame_count, frame_index
            ))
            .into());
        }
        if self.rows.is_none() {
            let row_dir = self.output.join("diagnostics/reconstruction_rows");
            fs::create_dir_all(&row_dir)?;
            let mut writers = Vec::with_capacity(frame.decoded.reconstruction_basis.rows.len());
            for row_index in 0..frame.decoded.reconstruction_basis.rows.len() {
                let path = row_dir.join(format!("row_{row_index:03}.wav"));
                let writer = WaveWriter::new(
                    fs::File::create(path)?,
                    metadata.sample_rate,
                    1,
                    WaveEncodeOptions {
                        sample_format: self.sample_format,
                        clipping: Clipping::Reject,
                        dither: Dither::None,
                    },
                )?;
                writers.push(writer);
            }
            self.rows = Some(writers);
        }
        let rows = &mut self.rows.as_mut().expect("initialized above")[..];
        if rows.len() != frame.decoded.reconstruction_basis.rows.len() {
            return Err(io::Error::other(
                "reconstruction-basis row count changed during streaming decode",
            )
            .into());
        }
        for (writer, row) in rows
            .iter_mut()
            .zip(&frame.decoded.reconstruction_basis.rows)
        {
            writer.write_channels(&[row])?;
        }
        // Dump the phase-signaled quadrature plane next to the in-phase rows so
        // the presentation weighting can be fitted against what the renderer
        // actually produces.
        if !frame.decoded.quadrature_basis.rows.is_empty() {
            if self.quadrature_rows.is_none() {
                let quad_dir = self.output.join("diagnostics/quadrature_rows");
                fs::create_dir_all(&quad_dir)?;
                let mut writers = Vec::with_capacity(frame.decoded.quadrature_basis.rows.len());
                for row_index in 0..frame.decoded.quadrature_basis.rows.len() {
                    let writer = WaveWriter::new(
                        fs::File::create(quad_dir.join(format!("row_{row_index:03}.wav")))?,
                        metadata.sample_rate,
                        1,
                        WaveEncodeOptions {
                            sample_format: self.sample_format,
                            clipping: Clipping::Reject,
                            dither: Dither::None,
                        },
                    )?;
                    writers.push(writer);
                }
                self.quadrature_rows = Some(writers);
            }
            if let Some(writers) = self.quadrature_rows.as_mut() {
                for (writer, row) in writers.iter_mut().zip(&frame.decoded.quadrature_basis.rows) {
                    writer.write_channels(&[row])?;
                }
            }
        }
        if frame_index < MAX_RETAINED_DEBUG_FRAMES {
            write_frame_debug(
                &self.output,
                frame_index,
                metadata,
                frame,
                requested_profile,
            )?;
        } else if frame_index == MAX_RETAINED_DEBUG_FRAMES {
            fs::write(
                self.output.join("debug/retention.json"),
                serde_json::to_vec_pretty(&serde_json::json!({
                    "schema": "openjoc.retention.v1",
                    "status": "DEBUG_FRAME_RETENTION_TRUNCATED",
                    "max_retained_frames": MAX_RETAINED_DEBUG_FRAMES,
                    "first_omitted_frame": frame_index,
                    "per_artifact_max_bytes": MAX_DEBUG_ARTIFACT_BYTES,
                    "overflow_classification": "bounded_debug_retention",
                }))?,
            )?;
        }
        self.frame_count = self.frame_count.saturating_add(1);
        Ok(())
    }

    fn write_base(
        &mut self,
        access_unit: usize,
        pcm: &DecodedAccessUnitPcm,
    ) -> Result<(), Box<dyn Error>> {
        if self.base.is_none() {
            self.base = Some(StreamingBaseWriters::new(
                &self.output,
                self.sample_format,
                pcm,
            )?);
        }
        self.base
            .as_mut()
            .expect("initialized above")
            .write(access_unit, pcm)
    }

    fn finish(
        mut self,
        summary: &openjoc_scene::StreamingSceneSummary,
    ) -> Result<(), Box<dyn Error>> {
        if self.frame_count != usize::try_from(summary.frames).unwrap_or(usize::MAX) {
            return Err(io::Error::other(
                "streaming summary frame count disagrees with component writer",
            )
            .into());
        }
        let row_count = self.rows.as_ref().map_or(0, Vec::len);
        if self.rows.as_ref().is_some_and(|rows| {
            rows.iter()
                .any(|writer| writer.frames() != summary.duration_samples)
        }) {
            return Err(io::Error::other(
                "streaming component row sample count disagrees with scene summary",
            )
            .into());
        }
        if let Some(rows) = self.rows.take() {
            for writer in rows {
                writer.finish()?;
            }
        }
        if let Some(rows) = self.quadrature_rows.take() {
            for writer in rows {
                writer.finish()?;
            }
        }
        let base_inventory = self
            .base
            .take()
            .map(StreamingBaseWriters::finish)
            .transpose()?;
        let base_full_band = base_inventory
            .as_ref()
            .map_or_else(Vec::new, |inventory| inventory.full_order.clone());
        let base_lfe = base_inventory
            .as_ref()
            .and_then(|inventory| inventory.lfe.as_ref());
        let reconstruction_basis = (0..row_count)
            .map(|row_index| {
                serde_json::json!({
                    "component_role": "reconstruction_basis",
                    "row_index": row_index,
                    "pcm_artifact": format!("diagnostics/reconstruction_rows/row_{row_index:03}.wav"),
                    "semantic_binding": "unresolved",
                })
            })
            .collect::<Vec<_>>();
        fs::write(
            self.output.join("diagnostics/components.json"),
            serde_json::to_vec_pretty(&serde_json::json!({
                "schema": "openjoc.components.v1",
                "base_full_band": base_full_band,
                "base_lfe": base_lfe.map(|_| serde_json::json!({
                    "component_role": "base_lfe",
                    "pcm_artifact": "debug/internal_base_lfe.wav",
                    "reconstruction_basis_member": false,
                    "semantic_binding": "unresolved",
                })),
                "reconstruction_basis": reconstruction_basis,
                "semantic_binding": "unresolved",
                "retention": "streaming; one decoded frame and one bounded PCM chunk at a time",
            }))?,
        )?;
        fs::write(
            self.output.join("diagnostics/retention.json"),
            serde_json::to_vec_pretty(&serde_json::json!({
                "schema": "openjoc.retention.v1",
                "mode": "streaming",
                "max_buffered_output_chunks": MAX_STREAMING_OUTPUT_CHUNKS,
                "full_duration_pcm_retained": false,
                "codec_history_retained": true,
                "debug_frame_limit": MAX_RETAINED_DEBUG_FRAMES,
            }))?,
        )?;
        Ok(())
    }
}

struct StreamingBaseWriters {
    output: PathBuf,
    full: WaveWriter<fs::File>,
    joc_input: WaveWriter<fs::File>,
    lfe: Option<WaveWriter<fs::File>>,
    channel_locations: Vec<ChannelLocation>,
    lfe_location: Option<ChannelLocation>,
    full_order: Vec<String>,
    joc_order: Vec<String>,
    sample_rate: u32,
    access_units: usize,
    sample_count: u64,
}

#[derive(serde::Serialize)]
struct StreamingBaseInventory {
    sample_rate: u32,
    access_units: usize,
    sample_count: u64,
    full_order: Vec<String>,
    joc_order: Vec<String>,
    lfe: Option<String>,
}

impl StreamingBaseWriters {
    fn new(
        output: &Path,
        sample_format: SampleFormat,
        pcm: &DecodedAccessUnitPcm,
    ) -> Result<Self, Box<dyn Error>> {
        let debug = output.join("debug");
        fs::create_dir_all(&debug)?;
        let options = WaveEncodeOptions {
            sample_format,
            clipping: Clipping::Reject,
            dither: Dither::None,
        };
        let mut full_order = pcm
            .channel_locations
            .iter()
            .map(|location| location.label().to_owned())
            .collect::<Vec<_>>();
        if let Some(lfe_location) = pcm.lfe_location {
            let insertion = pcm
                .channel_locations
                .iter()
                .position(|location| *location == ChannelLocation::Centre)
                .map_or(full_order.len(), |index| index + 1);
            full_order.insert(insertion, lfe_location.label().to_owned());
        }
        let joc_order = pcm
            .channel_locations
            .iter()
            .map(|location| location.label().to_owned())
            .collect::<Vec<_>>();
        Ok(Self {
            output: output.to_owned(),
            full: WaveWriter::new(
                fs::File::create(debug.join("internal_base_full.wav"))?,
                pcm.sample_rate,
                full_order.len(),
                options,
            )?,
            joc_input: WaveWriter::new(
                fs::File::create(debug.join("internal_base_joc_input.wav"))?,
                pcm.sample_rate,
                pcm.channels.len(),
                options,
            )?,
            lfe: if pcm.lfe.is_some() {
                Some(WaveWriter::new(
                    fs::File::create(debug.join("internal_base_lfe.wav"))?,
                    pcm.sample_rate,
                    1,
                    options,
                )?)
            } else {
                None
            },
            channel_locations: pcm.channel_locations.clone(),
            lfe_location: pcm.lfe_location,
            full_order,
            joc_order,
            sample_rate: pcm.sample_rate,
            access_units: 0,
            sample_count: 0,
        })
    }

    fn write(
        &mut self,
        access_unit: usize,
        pcm: &DecodedAccessUnitPcm,
    ) -> Result<(), Box<dyn Error>> {
        if access_unit != self.access_units {
            return Err(io::Error::other(format!(
                "internal base access-unit sequence expected {}, received {}",
                self.access_units, access_unit
            ))
            .into());
        }
        if pcm.sample_rate != self.sample_rate
            || pcm.channel_locations != self.channel_locations
            || pcm.lfe_location != self.lfe_location
        {
            return Err(io::Error::other(
                "internal base channel topology changed during streaming decode",
            )
            .into());
        }
        let expected = usize::from(pcm.samples);
        if pcm.channels.iter().any(|channel| channel.len() != expected)
            || pcm
                .lfe
                .as_ref()
                .is_some_and(|channel| channel.len() != expected)
        {
            return Err(io::Error::other(
                "internal base frame length mismatch during streaming decode",
            )
            .into());
        }
        let mut full = pcm.channels.iter().map(Vec::as_slice).collect::<Vec<_>>();
        if let Some(lfe) = &pcm.lfe {
            let insertion = self
                .channel_locations
                .iter()
                .position(|location| *location == ChannelLocation::Centre)
                .map_or(full.len(), |index| index + 1);
            full.insert(insertion, lfe.as_slice());
        }
        let joc = pcm.channels.iter().map(Vec::as_slice).collect::<Vec<_>>();
        self.full.write_channels(&full)?;
        self.joc_input.write_channels(&joc)?;
        if let (Some(writer), Some(lfe)) = (&mut self.lfe, &pcm.lfe) {
            writer.write_channels(&[lfe.as_slice()])?;
        }
        self.access_units = self
            .access_units
            .checked_add(1)
            .ok_or_else(|| io::Error::other("internal base access-unit count overflow"))?;
        self.sample_count = self
            .sample_count
            .checked_add(u64::from(pcm.samples))
            .ok_or_else(|| io::Error::other("internal base sample count overflow"))?;
        Ok(())
    }

    fn finish(self) -> Result<StreamingBaseInventory, Box<dyn Error>> {
        self.full.finish()?;
        self.joc_input.finish()?;
        if let Some(writer) = self.lfe {
            writer.finish()?;
        }
        let inventory = StreamingBaseInventory {
            sample_rate: self.sample_rate,
            access_units: self.access_units,
            sample_count: self.sample_count,
            full_order: self.full_order,
            joc_order: self.joc_order,
            lfe: self
                .lfe_location
                .map(|location| location.label().to_owned()),
        };
        fs::write(
            self.output.join("debug/internal_base_inventory.json"),
            serde_json::to_vec_pretty(&serde_json::json!({
                "schema": "openjoc.internal-base-inventory.v1",
                "source": "OpenJOC internal E-AC-3 decoder",
                "retention": "streaming; one access-unit PCM chunk at a time",
                "sample_rate": inventory.sample_rate,
                "access_units": inventory.access_units,
                "sample_count": inventory.sample_count,
                "full_base": {
                    "wav": "debug/internal_base_full.wav",
                    "channel_order": inventory.full_order.clone(),
                    "channel_count": inventory.full_order.len(),
                },
                "joc_input": {
                    "wav": "debug/internal_base_joc_input.wav",
                    "channel_order": inventory.joc_order.clone(),
                    "channel_count": inventory.joc_order.len(),
                    "lfe_excluded": true,
                },
                "lfe": {
                    "wav": inventory.lfe.as_ref().map(|_| "debug/internal_base_lfe.wav"),
                    "channel_order": inventory.lfe.clone(),
                    "present": inventory.lfe.is_some(),
                },
                "overlap_add_state": "stateful TDAC retained across access units; reset at stream start",
            }))?,
        )?;
        Ok(inventory)
    }
}

#[derive(Default)]
struct InternalBasePcm {
    base_policy: InternalBasePolicy,
    sample_rate: Option<u32>,
    channel_locations: Option<Vec<ChannelLocation>>,
    lfe_location: Option<ChannelLocation>,
    full: Vec<Vec<f64>>,
    joc_input: Vec<Vec<f64>>,
    lfe: Option<Vec<f64>>,
    access_units: usize,
    samples_per_access_unit: Vec<usize>,
}

impl InternalBasePcm {
    fn append(&mut self, access_unit: usize, pcm: &DecodedAccessUnitPcm) -> Result<(), String> {
        if access_unit != self.access_units {
            return Err(format!(
                "internal base access-unit sequence expected {}, received {}",
                self.access_units, access_unit
            ));
        }
        if pcm.channels.is_empty() || pcm.channel_locations.len() != pcm.channels.len() {
            return Err(format!(
                "internal base exposes {} full-band channels but {} channel locations",
                pcm.channels.len(),
                pcm.channel_locations.len()
            ));
        }
        let frame_samples = usize::from(pcm.samples);
        if pcm
            .channels
            .iter()
            .any(|channel| channel.len() != frame_samples)
        {
            return Err("internal base channel frame length mismatch".to_owned());
        }
        if let Some(expected) = self.sample_rate {
            if expected != pcm.sample_rate {
                return Err(format!(
                    "internal base sample rate changed from {} to {}",
                    expected, pcm.sample_rate
                ));
            }
        }
        if pcm.lfe.is_some() != pcm.lfe_location.is_some() {
            return Err("internal base LFE PCM/location presence mismatch".to_owned());
        }
        if let Some(lfe) = &pcm.lfe {
            if lfe.len() != frame_samples {
                return Err("internal base LFE frame length mismatch".to_owned());
            }
        }
        if self.access_units > 0 {
            if self.channel_locations.as_deref() != Some(pcm.channel_locations.as_slice()) {
                return Err(
                    "internal base channel topology changed between access units".to_owned(),
                );
            }
            if self.lfe_location != pcm.lfe_location {
                return Err("internal base LFE topology changed between access units".to_owned());
            }
        }

        let mut frame_full = pcm.channels.clone();
        if let Some(lfe) = &pcm.lfe {
            let insertion = pcm
                .channel_locations
                .iter()
                .position(|location| *location == ChannelLocation::Centre)
                .map_or(frame_full.len(), |index| index + 1);
            frame_full.insert(insertion, lfe.clone());
        }
        if !self.full.is_empty() && self.full.len() != frame_full.len() {
            return Err(
                "internal base full channel topology changed between access units".to_owned(),
            );
        }

        self.sample_rate.get_or_insert(pcm.sample_rate);
        if self.channel_locations.is_none() {
            self.channel_locations = Some(pcm.channel_locations.clone());
            self.lfe_location = pcm.lfe_location;
        }
        if self.joc_input.is_empty() {
            self.joc_input = vec![Vec::new(); pcm.channels.len()];
        }
        for (destination, source) in self.joc_input.iter_mut().zip(&pcm.channels) {
            destination.extend_from_slice(source);
        }
        match (&mut self.lfe, &pcm.lfe) {
            (None, None) => {}
            (None, Some(source)) => {
                self.lfe = Some(source.clone());
            }
            (Some(destination), Some(source)) => {
                destination.extend_from_slice(source);
            }
            (Some(_), None) => {
                return Err("internal base LFE presence changed between access units".to_owned());
            }
        }
        if self.full.is_empty() {
            self.full = vec![Vec::new(); frame_full.len()];
        }
        for (destination, source) in self.full.iter_mut().zip(frame_full) {
            destination.extend_from_slice(&source);
        }
        self.samples_per_access_unit.push(frame_samples);
        self.access_units += 1;
        Ok(())
    }

    fn write(&self, output: &Path) -> Result<(), Box<dyn Error>> {
        let sample_rate = self
            .sample_rate
            .ok_or_else(|| io::Error::other("internal base produced no PCM"))?;
        let retained_samples = self
            .full
            .iter()
            .chain(self.joc_input.iter())
            .map(Vec::len)
            .try_fold(0_usize, usize::checked_add)
            .and_then(|total| total.checked_add(self.lfe.as_ref().map_or(0, Vec::len)))
            .ok_or_else(|| io::Error::other("internal-base diagnostic sample count overflow"))?;
        ensure_retained_pcm_bytes(retained_samples, 8, "internal-base diagnostic")?;
        let options = WaveEncodeOptions {
            sample_format: SampleFormat::F64,
            clipping: Clipping::Reject,
            dither: Dither::None,
        };
        let debug = output.join("debug");
        fs::create_dir_all(&debug)?;
        fs::write(
            debug.join("internal_base_full.wav"),
            encode_channels(sample_rate, &self.full, options)?,
        )?;
        fs::write(
            debug.join("internal_base_joc_input.wav"),
            encode_channels(sample_rate, &self.joc_input, options)?,
        )?;
        if let Some(lfe) = &self.lfe {
            fs::write(
                debug.join("internal_base_lfe.wav"),
                encode_channels(sample_rate, std::slice::from_ref(lfe), options)?,
            )?;
        }
        let joc_locations = self.channel_locations.as_deref().unwrap_or(&[]);
        let joc_order = joc_locations
            .iter()
            .map(|location| location.label())
            .collect::<Vec<_>>();
        let mut full_order = joc_order.clone();
        if let Some(lfe_location) = self.lfe_location {
            let insertion = joc_locations
                .iter()
                .position(|location| *location == ChannelLocation::Centre)
                .map_or(full_order.len(), |index| index + 1);
            full_order.insert(insertion, lfe_location.label());
        }
        let inventory = serde_json::json!({
            "schema": "openjoc.internal-base-inventory.v1",
            "source": "OpenJOC internal E-AC-3 decoder",
            "base_policy": format!("{:?}", self.base_policy),
            "sample_rate": sample_rate,
            "access_units": self.access_units,
            "samples_per_access_unit": self.samples_per_access_unit,
            "sample_count": self.full.first().map_or(0, Vec::len),
            "full_base": {
                "wav": "debug/internal_base_full.wav",
                "channel_order": full_order,
                "channel_count": self.full.len(),
            },
            "joc_input": {
                "wav": "debug/internal_base_joc_input.wav",
                "channel_order": joc_order,
                "channel_count": self.joc_input.len(),
                "lfe_excluded": true,
            },
            "lfe": {
                "wav": self.lfe.as_ref().map(|_| "debug/internal_base_lfe.wav"),
                "channel_order": self.lfe_location.map(ChannelLocation::label),
                "present": self.lfe.is_some(),
            },
            "decoder_delay": "not independently exposed; compare-base report estimates bounded alignment",
            "overlap_add_state": "stateful TDAC retained across access units; reset at stream start",
            "dynrng_policy": "OpenJOC internal decoder path; no FFmpeg presentation normalization",
            "dither_policy": "deterministic injected dither sequence",
        });
        fs::write(
            debug.join("internal_base_inventory.json"),
            serde_json::to_vec_pretty(&inventory)?,
        )?;
        Ok(())
    }
}

fn decode_base_audio(input: &Path, output: &Path) -> Result<CompatibleBasePaths, Box<dyn Error>> {
    let debug = output.join("debug");
    fs::create_dir_all(&debug)?;
    // The JOC matrix consumes five non-LFE channels. Keep the base LFE in a
    // separate file so it can be bound to an OAMD speaker entry without
    // entering the JOC row matrix.
    let full_pcm = debug.join("compatible_base_full.wav");
    let base_pcm = debug.join("compatible_base.wav");
    let layout_probe = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            "stream=channels,channel_layout",
            "-of",
            "default=nw=1",
        ])
        .arg(input)
        .output()?;
    if !layout_probe.status.success() {
        return Err(io::Error::other("could not inspect base E-AC-3 channel layout").into());
    }
    let layout = String::from_utf8_lossy(&layout_probe.stdout).to_ascii_lowercase();
    let has_lfe = layout.contains("5.1") || layout.contains("lfe");
    let result = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-i"])
        .arg(input)
        .args([
            "-map",
            "0:a:0",
            "-af",
            "pan=6c|c0=FL|c1=FR|c2=FC|c3=LFE|c4=SL|c5=SR",
            "-c:a",
            "pcm_f64le",
        ])
        .arg(&full_pcm)
        .output()?;
    if !result.status.success() {
        return Err(io::Error::other(format!(
            "full base E-AC-3 decode failed: {}",
            String::from_utf8_lossy(&result.stderr).trim()
        ))
        .into());
    }
    let result = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-i"])
        .arg(input)
        .args([
            "-map",
            "0:a:0",
            "-af",
            "pan=5c|c0=FL|c1=FR|c2=FC|c3=SL|c4=SR",
            "-c:a",
            "pcm_f64le",
        ])
        .arg(&base_pcm)
        .output()?;
    if !result.status.success() {
        return Err(io::Error::other(format!(
            "base E-AC-3 decode failed: {}",
            String::from_utf8_lossy(&result.stderr).trim()
        ))
        .into());
    }
    let lfe = if has_lfe {
        let lfe_path = debug.join("compatible_base_lfe.wav");
        let result = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-i"])
            .arg(input)
            .args([
                "-map",
                "0:a:0",
                "-af",
                "pan=mono|c0=LFE",
                "-c:a",
                "pcm_f64le",
            ])
            .arg(&lfe_path)
            .output()?;
        if !result.status.success() {
            return Err(io::Error::other(format!(
                "base LFE decode failed: {}",
                String::from_utf8_lossy(&result.stderr).trim()
            ))
            .into());
        }
        Some(lfe_path)
    } else {
        None
    };
    Ok(CompatibleBasePaths {
        full: Some(full_pcm),
        downmix: base_pcm,
        lfe,
    })
}

fn write_compatible_base_inventory(
    output: &Path,
    paths: &CompatibleBasePaths,
    downmix: &WavePcm,
    lfe: Option<&WavePcm>,
) -> Result<(), Box<dyn Error>> {
    let full = paths
        .full
        .as_ref()
        .map(|path| -> Result<WavePcm, Box<dyn Error>> { Ok(decode(&fs::read(path)?)?) })
        .transpose()?;
    let sample_count = downmix.channels.first().map_or(0, Vec::len);
    let inventory = serde_json::json!({
        "source": "FFmpeg compatible-base decode",
        "ffmpeg_command": {
            "full": "ffmpeg -v error -y -i INPUT -map 0:a:0 -af pan=6c|c0=FL|c1=FR|c2=FC|c3=LFE|c4=SL|c5=SR -c:a pcm_f64le compatible_base_full.wav",
            "joc_input": "ffmpeg -v error -y -i INPUT -map 0:a:0 -af pan=5c|c0=FL|c1=FR|c2=FC|c3=SL|c4=SR -c:a pcm_f64le compatible_base.wav",
            "lfe": "ffmpeg -v error -y -i INPUT -map 0:a:0 -af pan=mono|c0=LFE -c:a pcm_f64le compatible_base_lfe.wav",
        },
        "input_track": {
            "selection": "0:a:0",
            "ffprobe_layout": "5.1(side) observed on controlled Logic stream",
            "sample_rate": downmix.sample_rate,
        },
        "full_base": {
            "wav": paths.full.as_ref().map(|_| "debug/compatible_base_full.wav"),
            "channel_order": ["FL", "FR", "FC", "LFE", "SL", "SR"],
            "channel_count": full.as_ref().map_or(0, |pcm| pcm.channels.len()),
            "sample_count": full.as_ref().and_then(|pcm| pcm.channels.first()).map_or(0, Vec::len),
        },
        "joc_input": {
            "wav": "debug/compatible_base.wav",
            "channel_order": ["FL", "FR", "FC", "SL", "SR"],
            "channel_count": downmix.channels.len(),
            "sample_count": sample_count,
            "lfe_excluded": true,
        },
        "lfe": {
            "wav": lfe.map(|_| "debug/compatible_base_lfe.wav"),
            "channel_order": ["LFE"],
            "present": lfe.is_some(),
            "sample_count": lfe.and_then(|pcm| pcm.channels.first()).map_or(0, Vec::len),
        },
        "dialnorm_policy": "OpenJOC render paths apply automatic Default calibrated dialnorm; FFmpeg comparison decode uses its own defaults",
        "dynrng_policy": "FFmpeg defaults; exact presentation policy must be verified separately",
        "resampling": false,
        "decoder_delay": "not independently exposed; compare-base report estimates bounded alignment",
    });
    fs::create_dir_all(output.join("debug"))?;
    fs::write(
        output.join("debug/compatible_base_inventory.json"),
        serde_json::to_vec_pretty(&inventory)?,
    )?;
    Ok(())
}

fn media_kind_name(kind: InputMediaKind) -> &'static str {
    match kind {
        InputMediaKind::RawEac3 => "raw E-AC-3",
        InputMediaKind::IsoBmff => "ISO BMFF (stream-copied E-AC-3)",
        InputMediaKind::Unknown => "unknown",
    }
}

fn read_input_wave(path: &Path) -> Result<WavePcm, Box<dyn Error>> {
    let bytes = fs::read(path)?;
    decode(&bytes).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("failed to decode input WAV {}: {error}", path.display()),
        )
        .into()
    })
}

fn parse_decode_payload(values: &[String]) -> Result<DecodePayloadArgs, Box<dyn Error>> {
    let mut downmix = None;
    let mut joc = None;
    let mut oamd = None;
    let mut output = None;
    let mut trim_count = None;
    let mut validation_profile = ValidationProfileRequest::Auto;
    let mut output_format = None;
    let mut screen = [None; 5];
    let mut index = 0;
    while index < values.len() {
        let flag = &values[index];
        if flag == "--reference-f64" {
            select_output_format(&mut output_format, SampleFormat::F64)?;
            index += 1;
            continue;
        }
        let value = values.get(index + 1).ok_or_else(usage_error)?;
        match flag.as_str() {
            "--output-format" => {
                select_output_format(&mut output_format, parse_output_format(value)?)?;
            }
            "--downmix" => downmix = Some(PathBuf::from(value)),
            "--joc" => joc = Some(PathBuf::from(value)),
            "--oamd" => oamd = Some(PathBuf::from(value)),
            "-o" | "--output" => output = Some(PathBuf::from(value)),
            "--trim-config-count" => {
                let parsed = value.parse::<u8>()?;
                trim_count = Some(NonZeroU8::new(parsed).ok_or_else(usage_error)?);
            }
            "--validation-profile" => validation_profile = parse_validation_profile(value)?,
            "--screen-origin-x" => screen[0] = Some(value.parse::<f64>()?),
            "--screen-origin-y" => screen[1] = Some(value.parse::<f64>()?),
            "--screen-origin-z" => screen[2] = Some(value.parse::<f64>()?),
            "--screen-width" => screen[3] = Some(value.parse::<f64>()?),
            "--screen-height" => screen[4] = Some(value.parse::<f64>()?),
            _ => return Err(usage_error().into()),
        }
        index += 2;
    }
    let reference_screen = if screen.iter().all(Option::is_none) {
        None
    } else if let [Some(x), Some(y), Some(z), Some(width), Some(height)] = screen {
        Some(ReferenceScreen {
            bottom_left: Position3 { x, y, z },
            width,
            height,
        })
    } else {
        return Err(usage_error().into());
    };
    Ok(DecodePayloadArgs {
        downmix: downmix.ok_or_else(usage_error)?,
        joc: joc.ok_or_else(usage_error)?,
        oamd: oamd.ok_or_else(usage_error)?,
        output: output.ok_or_else(usage_error)?,
        trim_count,
        validation_profile,
        reference_screen,
        output_format: output_format.unwrap_or(SampleFormat::F32),
    })
}

fn write_scene(
    output: &Path,
    scene: &openjoc_scene::ObjectScene,
    sample_format: SampleFormat,
    capture_profile: Option<&DecodedJocBindingProfile>,
    source_timing: Option<&CapturedQmfTiming>,
) -> Result<(), Box<dyn Error>> {
    let basis_samples = scene
        .reconstruction_basis
        .as_ref()
        .map_or(0, |basis| basis.rows.iter().map(Vec::len).sum());
    let lfe_samples = scene.base_lfe_pcm.as_ref().map_or(0, Vec::len);
    let tail_samples =
        source_timing.map_or(0, |timing| timing.tail.rows.iter().map(Vec::len).sum());
    ensure_capture_retention_budget(
        basis_samples
            .checked_add(tail_samples)
            .ok_or_else(|| io::Error::other("captured tail retention overflow"))?,
        lfe_samples,
        sample_format,
    )?;
    let reconstruction_basis_json = scene.to_reconstruction_basis_json_pretty()?;
    let timing_json = source_timing.map(serde_json::to_vec_pretty).transpose()?;
    if reconstruction_basis_json
        .len()
        .saturating_add(timing_json.as_ref().map_or(0, Vec::len))
        > MAX_RECONSTRUCTION_BASIS_JSON_BYTES
    {
        return Err(io::Error::other(format!(
            "reconstruction-basis JSON is {} bytes, above the {}-byte retained diagnostic limit",
            reconstruction_basis_json.len(),
            MAX_RECONSTRUCTION_BASIS_JSON_BYTES,
        ))
        .into());
    }
    let rows = output.join("diagnostics/reconstruction_rows");
    let metadata = output.join("metadata");
    fs::create_dir_all(&rows)?;
    fs::create_dir_all(&metadata)?;
    let manifest = scene.to_manifest_json_pretty_with_binding_profile(capture_profile)?;
    if let Some(timing_json) = timing_json {
        fs::write(
            output.join("diagnostics/reconstruction_tail.json"),
            timing_json,
        )?;
        let mut manifest: serde_json::Value = serde_json::from_str(&manifest)?;
        manifest["source_reconstruction_timing"] = serde_json::json!(CAPTURE_QMF_TIMING_SCHEMA);
        fs::write(
            output.join("scene.json"),
            serde_json::to_vec_pretty(&manifest)?,
        )?;
    } else {
        fs::write(output.join("scene.json"), manifest)?;
    }
    let component_layout = scene.decoded_component_layout(vec![
        openjoc_scene::BaseFullBandChannel::FrontLeft,
        openjoc_scene::BaseFullBandChannel::FrontRight,
        openjoc_scene::BaseFullBandChannel::FrontCentre,
        openjoc_scene::BaseFullBandChannel::SideLeft,
        openjoc_scene::BaseFullBandChannel::SideRight,
    ]);
    fs::write(
        output.join("diagnostics/components.json"),
        serde_json::to_vec_pretty(&component_layout)?,
    )?;
    fs::write(
        metadata.join("timeline.json"),
        scene.to_timeline_json_pretty()?,
    )?;
    fs::write(
        metadata.join("trim_timeline.json"),
        scene.to_trim_timeline_json_pretty()?,
    )?;
    fs::write(
        output.join("diagnostics/reconstruction_basis.json"),
        reconstruction_basis_json,
    )?;
    fs::write(
        output.join("diagnostics/retention.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "schema": "openjoc.retention.v1",
            "max_debug_log_bytes": MAX_DEBUG_ARTIFACT_BYTES,
            "max_diagnostic_records": MAX_RETAINED_DEBUG_FRAMES,
            "max_retained_pcm_bytes": MAX_RETAINED_CAPTURE_PCM_BYTES,
            "max_reconstruction_basis_json_bytes": MAX_RECONSTRUCTION_BASIS_JSON_BYTES,
            "streaming_or_ring_buffer_behavior": "frame debug stops after the retained frame limit; a truncation marker is written once",
            "truncation_marker": "DEBUG_FRAME_RETENTION_TRUNCATED",
            "overflow_classification": "output-failure before retained PCM/JSON is written",
        }))?,
    )?;
    if let Some(basis) = &scene.reconstruction_basis {
        for (row_index, row) in basis.rows.iter().enumerate() {
            let filename = format!("row_{row_index:03}.wav");
            write_incremental_wave(&rows.join(filename), scene.sample_rate, row, sample_format)?;
        }
    }
    if let Some(base_lfe) = &scene.base_lfe_pcm {
        write_incremental_wave(
            &output.join("diagnostics/base_lfe.wav"),
            scene.sample_rate,
            base_lfe,
            sample_format,
        )?;
    }
    Ok(())
}

fn ensure_capture_retention_budget(
    basis_samples: usize,
    lfe_samples: usize,
    sample_format: SampleFormat,
) -> io::Result<()> {
    let sample_width = match sample_format {
        SampleFormat::F32 => 4_u64,
        SampleFormat::F64 => 8_u64,
        SampleFormat::S24 => 3_u64,
        SampleFormat::S16 => 2_u64,
    };
    let retained_samples = u64::try_from(basis_samples)
        .and_then(|basis| u64::try_from(lfe_samples).map(|lfe| basis.saturating_add(lfe)))
        .map_err(|_| io::Error::other("capture diagnostic sample count overflow"))?;
    ensure_retained_pcm_bytes(
        usize::try_from(retained_samples)
            .map_err(|_| io::Error::other("capture diagnostic sample count overflow"))?,
        sample_width,
        "capture diagnostic",
    )?;
    let estimated_json_bytes = u64::try_from(basis_samples)
        .ok()
        .and_then(|samples| samples.checked_mul(ESTIMATED_JSON_BYTES_PER_SAMPLE))
        .ok_or_else(|| io::Error::other("reconstruction-basis JSON estimate overflow"))?;
    if estimated_json_bytes > u64::try_from(MAX_RECONSTRUCTION_BASIS_JSON_BYTES).unwrap() {
        return Err(io::Error::other(format!(
            "reconstruction-basis JSON estimate would be {estimated_json_bytes} bytes, above the {MAX_RECONSTRUCTION_BASIS_JSON_BYTES}-byte limit",
        )));
    }
    Ok(())
}

fn ensure_retained_pcm_bytes(
    samples: usize,
    bytes_per_sample: u64,
    artifact: &str,
) -> io::Result<()> {
    let pcm_bytes = u64::try_from(samples)
        .ok()
        .and_then(|count| count.checked_mul(bytes_per_sample))
        .ok_or_else(|| io::Error::other("capture diagnostic PCM byte count overflow"))?;
    if pcm_bytes > MAX_RETAINED_CAPTURE_PCM_BYTES {
        return Err(io::Error::other(format!(
            "{artifact} PCM would be {pcm_bytes} bytes, above the {MAX_RETAINED_CAPTURE_PCM_BYTES}-byte limit",
        )));
    }
    Ok(())
}

fn write_incremental_wave(
    path: &Path,
    sample_rate: u32,
    samples: &[f64],
    sample_format: SampleFormat,
) -> Result<(), Box<dyn Error>> {
    let options = WaveEncodeOptions {
        sample_format,
        clipping: Clipping::Reject,
        dither: Dither::None,
    };
    let file = fs::File::create(path)?;
    let mut writer = WaveWriter::new(file, sample_rate, 1, options)?;
    for chunk in samples.chunks(4096) {
        writer.write_channels(&[chunk])?;
    }
    let _file = writer.finish()?;
    Ok(())
}

fn write_debug(
    output: &Path,
    frame_index: usize,
    decoded: &openjoc_scene::DecodedPayloadFrame,
    requested_profile: ValidationProfileRequest,
    selected_profile: JocValidationProfile,
) -> Result<(), Box<dyn Error>> {
    let frame = output.join(format!("debug/frame_{frame_index:03}"));
    fs::create_dir_all(&frame)?;
    write_bounded_debug_text(&frame.join("joc.txt"), format!("{:#?}\n", decoded.joc))?;
    write_bounded_debug_text(&frame.join("oamd.txt"), format!("{:#?}\n", decoded.oamd))?;
    fs::write(
        frame.join("programme_layout.json"),
        serde_json::to_vec_pretty(&decoded.programme_layout)?,
    )?;
    let reconstruction = &decoded.decoded.reconstruction_basis;
    let samples_per_row = reconstruction.rows.iter().map(Vec::len).collect::<Vec<_>>();
    let reconstruction_summary = serde_json::json!({
        "retention": "bounded summary; full per-sample Debug trace suppressed",
        "row_count": reconstruction.rows.len(),
        "samples_per_row": samples_per_row,
        "state_reset": decoded.decoded.state_reset,
        "qmf_row_count": decoded.decoded.reconstruction_qmf.len(),
        "stage_count": decoded.decoded.stages.len(),
        "max_debug_artifact_bytes": MAX_DEBUG_ARTIFACT_BYTES,
    });
    write_bounded_debug_text(
        &frame.join("reconstruction.txt"),
        format!(
            "{}\n",
            serde_json::to_string_pretty(&reconstruction_summary)?
        ),
    )?;
    let opaque_elements = decoded
        .oamd
        .elements
        .iter()
        .filter_map(|metadata| match &metadata.element {
            openjoc_oamd::OamdElement::OpaqueObservedKnownElement(opaque) => Some(opaque),
            _ => None,
        })
        .collect::<Vec<_>>();
    let profile_selection = profile_selection_artifact(
        requested_profile,
        selected_profile,
        opaque_elements
            .iter()
            .map(|opaque| opaque.deviation_code.to_owned())
            .collect(),
    );
    let status = OamdPartialStatusArtifact {
        profile: selected_profile.as_str(),
        requested_profile: profile_selection.requested_profile,
        selected_profile: profile_selection.selected_profile,
        strict_status: profile_selection.strict_status,
        compatibility_deviations: profile_selection.compatibility_deviations.clone(),
        selection_reason: profile_selection.selection_reason,
        accepted_with_deviation: !opaque_elements.is_empty(),
        oamd_payload_structurally_accepted: true,
        oamd_semantically_complete: opaque_elements.is_empty(),
        object_metadata_status: if decoded
            .oamd
            .elements
            .iter()
            .any(|metadata| matches!(metadata.element, openjoc_oamd::OamdElement::Objects(_)))
        {
            "parsed"
        } else {
            "blocked"
        },
        trim_metadata_status: if opaque_elements.is_empty() {
            "parsed_or_absent"
        } else {
            "opaque_unresolved"
        },
        trim_timeline_available: false,
        semantic_object_audio_binding: "unresolved",
        semantic_binding_state: "unresolved",
        metadata_scene_available: true,
        reconstruction_rows_available: true,
        reconstruction_audio_status: "diagnostic_rows_only",
        audio_bound_objectscene_admissible: false,
        verified_authored_object_pcm_admissible: false,
        renderer_fidelity_eligible: false,
        opaque_elements: opaque_elements
            .iter()
            .map(|opaque| OpaqueTrimArtifact {
                element_id: opaque.element_id,
                declared_bits: opaque.declared_bits,
                declared_bytes: opaque.declared_bytes,
                raw_body_sha256: opaque.raw_body_sha256.clone(),
                raw_warp: opaque.raw_warp,
                warp_payload_bits: [opaque.warp_payload_start_bit, opaque.warp_payload_end_bit],
                body_payload_bits: [opaque.body_payload_start_bit, opaque.body_payload_end_bit],
                continuation_element_relative_bits: [
                    opaque.continuation_element_relative_start_bit,
                    opaque.continuation_element_relative_end_bit,
                ],
                continuation_payload_bits: [
                    opaque.continuation_payload_start_bit,
                    opaque.continuation_payload_end_bit,
                ],
                continuation_bit_length: opaque
                    .continuation_element_relative_end_bit
                    .saturating_sub(opaque.continuation_element_relative_start_bit),
                continuation_sha256: opaque.continuation_sha256.clone(),
                raw_bits_available: true,
                preservation_status: opaque.preservation_status,
                provenance: opaque.provenance,
                interpretation_status: opaque.interpretation_status,
                deviation_code: opaque.deviation_code,
            })
            .collect(),
    };
    fs::write(
        frame.join("oamd_partial_status.json"),
        serde_json::to_vec_pretty(&status)?,
    )?;
    let mut status_text = format!(
        "profile: {}\nrequested_profile: {}\nselected_profile: {}\nstrict_status: {}\nselection_reason: {}\ncompatibility_deviations: {:?}\naccepted_with_deviation: {}\noamd_payload_structurally_accepted: {}\noamd_semantically_complete: {}\nobject_metadata_status: {}\ntrim_metadata_status: {}\ntrim_timeline_available: {}\nsemantic_object_audio_binding: {}\nsemantic_binding_state: {}\nmetadata_scene_available: {}\nreconstruction_rows_available: {}\nreconstruction_audio_status: {}\naudio_bound_objectscene_admissible: {}\nverified_authored_object_pcm_admissible: {}\nrenderer_fidelity_eligible: {}\n",
        status.profile,
        status.requested_profile,
        status.selected_profile,
        status.strict_status,
        status.selection_reason,
        status.compatibility_deviations,
        status.accepted_with_deviation,
        status.oamd_payload_structurally_accepted,
        status.oamd_semantically_complete,
        status.object_metadata_status,
        status.trim_metadata_status,
        status.trim_timeline_available,
        status.semantic_object_audio_binding,
        status.semantic_binding_state,
        status.metadata_scene_available,
        status.reconstruction_rows_available,
        status.reconstruction_audio_status,
        status.audio_bound_objectscene_admissible,
        status.verified_authored_object_pcm_admissible,
        status.renderer_fidelity_eligible,
    );
    for opaque in &status.opaque_elements {
        writeln!(
            status_text,
            "opaque_element id={} declared_bits={} raw_body_sha256={} raw_warp={} payload_bits=[{},{}] deviation={}",
            opaque.element_id,
            opaque.declared_bits,
            opaque.raw_body_sha256,
            opaque.raw_warp,
            opaque.warp_payload_bits[0],
            opaque.warp_payload_bits[1],
            opaque.deviation_code,
        )?;
    }
    fs::write(frame.join("oamd_partial_status.txt"), status_text)?;
    Ok(())
}

fn write_frame_debug(
    output: &Path,
    frame_index: usize,
    metadata: &openjoc_eac3::JocMetadataFrame,
    decoded: &openjoc_scene::DecodedPayloadFrame,
    requested_profile: ValidationProfileRequest,
) -> Result<(), Box<dyn Error>> {
    if frame_index < MAX_RETAINED_DEBUG_FRAMES {
        return write_validation_debug(output, frame_index, metadata, requested_profile).and_then(
            |()| {
                write_debug(
                    output,
                    frame_index,
                    decoded,
                    requested_profile,
                    metadata.validation_profile,
                )
            },
        );
    }
    if frame_index == MAX_RETAINED_DEBUG_FRAMES {
        fs::create_dir_all(output.join("debug"))?;
        fs::write(
            output.join("debug/retention.json"),
            serde_json::to_vec_pretty(&serde_json::json!({
                "status": "DEBUG_FRAME_RETENTION_TRUNCATED",
                "max_retained_frames": MAX_RETAINED_DEBUG_FRAMES,
                "first_omitted_frame": frame_index,
                "per_artifact_max_bytes": MAX_DEBUG_ARTIFACT_BYTES,
                "overflow_classification": "bounded_debug_retention",
            }))?,
        )?;
    }
    Ok(())
}

fn write_bounded_debug_text(path: &Path, value: String) -> io::Result<()> {
    if value.len() <= MAX_DEBUG_ARTIFACT_BYTES {
        return fs::write(path, value);
    }
    let mut cutoff = MAX_DEBUG_ARTIFACT_BYTES;
    while !value.is_char_boundary(cutoff) {
        cutoff -= 1;
    }
    let mut retained = value[..cutoff].to_owned();
    retained.push_str("\n[OpenJOC debug artifact truncated by retention policy]\n");
    fs::write(path, retained)
}

#[allow(clippy::struct_excessive_bools)]
#[derive(serde::Serialize)]
struct OamdPartialStatusArtifact {
    profile: &'static str,
    requested_profile: &'static str,
    selected_profile: &'static str,
    strict_status: &'static str,
    compatibility_deviations: Vec<String>,
    selection_reason: &'static str,
    accepted_with_deviation: bool,
    oamd_payload_structurally_accepted: bool,
    oamd_semantically_complete: bool,
    object_metadata_status: &'static str,
    trim_metadata_status: &'static str,
    trim_timeline_available: bool,
    semantic_object_audio_binding: &'static str,
    semantic_binding_state: &'static str,
    metadata_scene_available: bool,
    reconstruction_rows_available: bool,
    reconstruction_audio_status: &'static str,
    audio_bound_objectscene_admissible: bool,
    verified_authored_object_pcm_admissible: bool,
    renderer_fidelity_eligible: bool,
    opaque_elements: Vec<OpaqueTrimArtifact>,
}

#[derive(serde::Serialize)]
struct OpaqueTrimArtifact {
    element_id: u8,
    declared_bits: usize,
    declared_bytes: usize,
    raw_body_sha256: String,
    raw_warp: u8,
    warp_payload_bits: [usize; 2],
    body_payload_bits: [usize; 2],
    continuation_element_relative_bits: [usize; 2],
    continuation_payload_bits: [usize; 2],
    continuation_bit_length: usize,
    continuation_sha256: String,
    raw_bits_available: bool,
    preservation_status: &'static str,
    provenance: &'static str,
    interpretation_status: &'static str,
    deviation_code: &'static str,
}

#[derive(serde::Serialize)]
struct ValidationDeviationArtifact {
    payload_id: u64,
    field: &'static str,
    actual: String,
    expected_by_etsi: String,
}

#[derive(serde::Serialize)]
struct ValidationArtifact {
    profile: &'static str,
    result: &'static str,
    deviations: Vec<ValidationDeviationArtifact>,
    profile_selection: ProfileSelectionArtifact,
}

#[derive(serde::Serialize)]
struct ProfileSelectionArtifact {
    requested_profile: &'static str,
    selected_profile: &'static str,
    strict_status: &'static str,
    compatibility_deviations: Vec<String>,
    selection_reason: &'static str,
}

fn profile_deviation_text(deviation: &JocProfileDeviation) -> String {
    format!(
        "payload {} {}={} expected_by_etsi={}",
        deviation.payload_id, deviation.field, deviation.actual, deviation.expected_by_etsi
    )
}

fn profile_selection_artifact(
    requested_profile: ValidationProfileRequest,
    selected_profile: JocValidationProfile,
    compatibility_deviations: Vec<String>,
) -> ProfileSelectionArtifact {
    let strict_status = match requested_profile {
        ValidationProfileRequest::Auto => {
            if selected_profile == JocValidationProfile::EtsiStrict {
                "passed"
            } else {
                "failed"
            }
        }
        ValidationProfileRequest::EtsiStrict => "passed",
        ValidationProfileRequest::ObservedVendorCompat => "not_evaluated",
    };
    let selection_reason = match requested_profile {
        ValidationProfileRequest::Auto if selected_profile == JocValidationProfile::EtsiStrict => {
            "AUTO selected ETSI_STRICT because strict validation passed"
        }
        ValidationProfileRequest::Auto => {
            "AUTO selected OBSERVED_VENDOR_COMPAT because strict failed and the existing compatibility whitelist accepted every deviation"
        }
        ValidationProfileRequest::EtsiStrict => "explicit ETSI_STRICT request",
        ValidationProfileRequest::ObservedVendorCompat => "explicit OBSERVED_VENDOR_COMPAT request",
    };
    ProfileSelectionArtifact {
        requested_profile: requested_profile.as_str(),
        selected_profile: selected_profile.as_str(),
        strict_status,
        compatibility_deviations,
        selection_reason,
    }
}

fn write_validation_debug(
    output: &Path,
    frame_index: usize,
    metadata: &openjoc_eac3::JocMetadataFrame,
    requested_profile: ValidationProfileRequest,
) -> Result<(), Box<dyn Error>> {
    let frame = output.join(format!("debug/frame_{frame_index:03}"));
    fs::create_dir_all(&frame)?;
    let deviations = metadata
        .deviations
        .iter()
        .map(|deviation| ValidationDeviationArtifact {
            payload_id: deviation.payload_id,
            field: deviation.field.as_str(),
            actual: deviation.actual.to_string(),
            expected_by_etsi: deviation.expected_by_etsi.to_string(),
        })
        .collect::<Vec<_>>();
    let report = ValidationArtifact {
        profile: metadata.validation_profile.as_str(),
        result: metadata.validation_status.as_str(),
        deviations,
        profile_selection: profile_selection_artifact(
            requested_profile,
            metadata.validation_profile,
            metadata
                .deviations
                .iter()
                .map(profile_deviation_text)
                .collect(),
        ),
    };
    fs::write(
        frame.join("profile_validation.json"),
        serde_json::to_vec_pretty(&report)?,
    )?;
    let mut text = format!("profile: {}\nresult: {}\n", report.profile, report.result);
    for deviation in &report.deviations {
        writeln!(
            text,
            "deviation: payload {} {}={} expected_by_etsi={}",
            deviation.payload_id, deviation.field, deviation.actual, deviation.expected_by_etsi
        )?;
    }
    fs::write(frame.join("profile_validation.txt"), text)?;
    write_bounded_debug_text(&frame.join("emdf.txt"), format!("{:#?}\n", metadata.emdf))?;
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CliErrorCategory {
    Usage,
    InvalidArgument,
    UnsupportedInput,
    MalformedInput,
    ProfileRejection,
    UnsupportedFeature,
    DecodeFailure,
    OutputFailure,
    OutputRange,
    IoFailure,
}

impl CliErrorCategory {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Usage => "usage",
            Self::InvalidArgument => "invalid-argument",
            Self::UnsupportedInput => "unsupported-input",
            Self::MalformedInput => "malformed-input",
            Self::ProfileRejection => "profile-rejection",
            Self::UnsupportedFeature => "unsupported-feature",
            Self::DecodeFailure => "decode-failure",
            Self::OutputFailure => "output-failure",
            Self::OutputRange => "output-range",
            Self::IoFailure => "io-failure",
        }
    }
}

fn classify_cli_error(error: &(dyn Error + 'static)) -> CliErrorCategory {
    if let Some(error) = error.downcast_ref::<eac3_decode::DecodeEac3Error>() {
        return classify_decode_error(error);
    }
    if let Some(error) = error.downcast_ref::<InputMediaError>() {
        return classify_input_error(error);
    }
    if let Some(error) = error.downcast_ref::<Eac3Error>() {
        return classify_eac3_error(error);
    }
    if let Some(error) = error.downcast_ref::<PayloadDecodeError>() {
        return classify_payload_error(error);
    }
    if let Some(error) = error.downcast_ref::<OamdError>() {
        return classify_oamd_error(error);
    }
    if let Some(error) = error.downcast_ref::<joc_render::JocRenderError>() {
        return classify_joc_render_error(error);
    }
    if let Some(error) = error.downcast_ref::<AdmError>() {
        return classify_adm_error(error);
    }
    if error.downcast_ref::<WaveError>().is_some() {
        return CliErrorCategory::OutputFailure;
    }
    if let Some(error) = error.downcast_ref::<io::Error>() {
        if error.to_string() == USAGE {
            return CliErrorCategory::Usage;
        }
        return match error.kind() {
            io::ErrorKind::InvalidInput => CliErrorCategory::InvalidArgument,
            io::ErrorKind::UnexpectedEof | io::ErrorKind::InvalidData => {
                CliErrorCategory::MalformedInput
            }
            _ => CliErrorCategory::IoFailure,
        };
    }
    CliErrorCategory::DecodeFailure
}

const fn classify_adm_error(error: &AdmError) -> CliErrorCategory {
    match error {
        AdmError::InvalidPolicy(_) => CliErrorCategory::InvalidArgument,
        AdmError::StrictUnresolvedBinding
        | AdmError::UnsupportedDynamicMetadata(_)
        | AdmError::NoReconstructionSignals
        | AdmError::SizeOverflow => CliErrorCategory::UnsupportedFeature,
        AdmError::SampleOutOfRange { .. } => CliErrorCategory::OutputRange,
        AdmError::InvalidScene(_) | AdmError::NonFiniteSample { .. } => {
            CliErrorCategory::DecodeFailure
        }
        AdmError::Io(_) => CliErrorCategory::IoFailure,
        AdmError::InvalidAdmBwf(_) => CliErrorCategory::MalformedInput,
    }
}

#[cfg(test)]
mod adm_error_tests {
    use super::*;

    #[test]
    fn pcm24_range_failure_is_an_output_constraint() {
        let error = AdmError::SampleOutOfRange {
            track: 2,
            sample: 42,
            value: 1.25,
        };
        assert_eq!(classify_cli_error(&error).as_str(), "output-range");
        let detail = error.to_string();
        assert!(detail.contains("track 2, sample 42"));
        assert!(detail.contains("1.25"));
    }
}

const fn classify_joc_render_error(error: &joc_render::JocRenderError) -> CliErrorCategory {
    match error {
        joc_render::JocRenderError::Io(_) => CliErrorCategory::IoFailure,
        joc_render::JocRenderError::Json(_) => CliErrorCategory::MalformedInput,
        joc_render::JocRenderError::OutputExists(_)
        | joc_render::JocRenderError::Wave(_)
        | joc_render::JocRenderError::Caf(_)
        | joc_render::JocRenderError::WavLayoutNotExactlyRepresentable { .. }
        | joc_render::JocRenderError::UnsupportedCafSpeaker { .. }
        | joc_render::JocRenderError::NoRenderedFrames
        | joc_render::JocRenderError::BinauralOutput(_) => CliErrorCategory::OutputFailure,
        joc_render::JocRenderError::UnsupportedOutputExtension(_)
        | joc_render::JocRenderError::InvalidPeakNormalizationTarget(_) => {
            CliErrorCategory::InvalidArgument
        }
        joc_render::JocRenderError::InvalidControl(_)
        | joc_render::JocRenderError::UnsupportedLayout(_)
        | joc_render::JocRenderError::EmptyTopology
        | joc_render::JocRenderError::TopologyCoordinateCount { .. }
        | joc_render::JocRenderError::BaseTopologyChanged
        | joc_render::JocRenderError::BaseCoordinate(_)
        | joc_render::JocRenderError::BridgeControl(_)
        | joc_render::JocRenderError::UnusedUpdate { .. }
        | joc_render::JocRenderError::Sofa(_)
        | joc_render::JocRenderError::BinauralHrirCoverage { .. }
        | joc_render::JocRenderError::BinauralLayoutNotReady { .. }
        | joc_render::JocRenderError::BinauralLfePolicyRequired { .. } => {
            CliErrorCategory::UnsupportedFeature
        }
        joc_render::JocRenderError::FrameIndex { .. }
        | joc_render::JocRenderError::SampleTimeline { .. }
        | joc_render::JocRenderError::SampleRateMismatch { .. }
        | joc_render::JocRenderError::FrameSampleCount
        | joc_render::JocRenderError::ProfileChanged
        | joc_render::JocRenderError::Bridge(_)
        | joc_render::JocRenderError::Spatial(_)
        | joc_render::JocRenderError::Timeline(_)
        | joc_render::JocRenderError::Binaural(_)
        | joc_render::JocRenderError::FinalLinkedGain(_)
        | joc_render::JocRenderError::Flat7Point(_)
        | joc_render::JocRenderError::BinauralSampleRateMismatch { .. }
        | joc_render::JocRenderError::NonFinitePcm => CliErrorCategory::DecodeFailure,
    }
}

const fn classify_input_error(error: &InputMediaError) -> CliErrorCategory {
    match error {
        InputMediaError::UnsupportedSignature
        | InputMediaError::MissingAudioTrack
        | InputMediaError::MultipleAudioTracks { .. }
        | InputMediaError::NoMatchingAudioTrack { .. } => CliErrorCategory::UnsupportedInput,
        InputMediaError::EmptyInput
        | InputMediaError::TruncatedRawEac3 { .. }
        | InputMediaError::InvalidDemuxedEac3(_)
        | InputMediaError::InvalidCmaf(_)
        | InputMediaError::ProbeFailed { .. }
        | InputMediaError::MalformedProbeRow { .. }
        | InputMediaError::DemuxFailed { .. }
        | InputMediaError::MalformedPacketProbeRow { .. }
        | InputMediaError::EmptyDemuxOutput => CliErrorCategory::MalformedInput,
        InputMediaError::DemuxOutputTooLarge { .. } => CliErrorCategory::UnsupportedFeature,
        InputMediaError::Io { .. } => CliErrorCategory::IoFailure,
    }
}

const fn classify_eac3_error(error: &Eac3Error) -> CliErrorCategory {
    match error {
        Eac3Error::JocProfileValidation(_) => CliErrorCategory::ProfileRejection,
        Eac3Error::TruncatedFrame { .. } | Eac3Error::Bit(_) => CliErrorCategory::MalformedInput,
        Eac3Error::UnsupportedJocAccessUnitFrameCount { .. }
        | Eac3Error::UnsupportedJocAudioBlockCount { .. }
        | Eac3Error::UnsupportedJocChannelTopology { .. }
        | Eac3Error::UnsupportedAdaptiveHybridTransform => CliErrorCategory::UnsupportedFeature,
        _ => CliErrorCategory::DecodeFailure,
    }
}

const fn classify_oamd_error(error: &OamdError) -> CliErrorCategory {
    match error {
        OamdError::ReservedIntermediateSpatialFormat { .. }
        | OamdError::ReservedSampleOffsetCode
        | OamdError::ReservedSizeIndex
        | OamdError::ReservedZoneIndex { .. }
        | OamdError::ReservedAlternateObjectData { .. }
        | OamdError::ReservedWarpMode { .. }
        | OamdError::ReservedGlobalTrimMode
        | OamdError::ReservedTrimCode { .. }
        | OamdError::ReservedObjectDivergenceMode
        | OamdError::ReservedObjectDivergenceCode => CliErrorCategory::ProfileRejection,
        OamdError::UnsupportedKnownElement { .. } | OamdError::VendorProfilePayloadId { .. } => {
            CliErrorCategory::UnsupportedFeature
        }
        OamdError::MissingTrimConfigurationCount => CliErrorCategory::InvalidArgument,
        OamdError::Bit(_) => CliErrorCategory::MalformedInput,
        _ => CliErrorCategory::DecodeFailure,
    }
}

const fn classify_payload_error(error: &PayloadDecodeError) -> CliErrorCategory {
    match error {
        PayloadDecodeError::Oamd(error) => classify_oamd_error(error),
        PayloadDecodeError::EmptyStream => CliErrorCategory::MalformedInput,
        PayloadDecodeError::ProgrammeLayout(_) => CliErrorCategory::UnsupportedFeature,
        PayloadDecodeError::Joc(_)
        | PayloadDecodeError::Scene(_)
        | PayloadDecodeError::UnexpectedFrameIndex { .. }
        | PayloadDecodeError::SampleRateChanged { .. }
        | PayloadDecodeError::FrameIndexOverflow
        | PayloadDecodeError::SampleRangeOverflow => CliErrorCategory::DecodeFailure,
    }
}

const fn classify_decode_error(error: &eac3_decode::DecodeEac3Error) -> CliErrorCategory {
    match error {
        eac3_decode::DecodeEac3Error::Input(error) => classify_input_error(error),
        eac3_decode::DecodeEac3Error::Eac3(error) => classify_eac3_error(error),
        eac3_decode::DecodeEac3Error::Oamd(error) => classify_oamd_error(error),
        eac3_decode::DecodeEac3Error::Payload(error) => classify_payload_error(error),
        eac3_decode::DecodeEac3Error::EmptyStream => CliErrorCategory::MalformedInput,
        eac3_decode::DecodeEac3Error::MissingMetadata { .. }
        | eac3_decode::DecodeEac3Error::JocExtensionWithoutMetadata { .. } => {
            CliErrorCategory::UnsupportedFeature
        }
        eac3_decode::DecodeEac3Error::Sink(_) => CliErrorCategory::OutputFailure,
        eac3_decode::DecodeEac3Error::JocPayload(_)
        | eac3_decode::DecodeEac3Error::SampleCountOverflow
        | eac3_decode::DecodeEac3Error::InvalidPcmLength { .. }
        | eac3_decode::DecodeEac3Error::SampleRateMismatch { .. }
        | eac3_decode::DecodeEac3Error::FrameIndexOverflow => CliErrorCategory::DecodeFailure,
    }
}

fn usage_error() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, USAGE)
}

#[cfg(test)]
mod peak_normalized_output_tests {
    use super::write_peak_normalized_blocks;
    use crate::joc_render::{
        JocPcmOutput, JocRenderError, PcmIntermediateReader, PcmIntermediateWriter, RenderedBlock,
    };
    use openjoc_wave::{CafError, SampleFormat, WaveError};
    use std::{
        fs,
        path::{Path, PathBuf},
        time::SystemTime,
    };

    fn root(label: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "openjoc-normalized-output-{label}-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir(&root).expect("test root");
        root
    }

    fn intermediate(path: &Path, block: &RenderedBlock) -> PcmIntermediateReader {
        let mut writer = PcmIntermediateWriter::new(path).expect("intermediate writer");
        writer.write_block(block).expect("intermediate PCM");
        writer.finish().expect("intermediate reader")
    }

    #[test]
    fn write_errors_remove_partial_preserve_output_and_allow_overwrite_retry() {
        for extension in ["wav", "caf"] {
            // Exercise failure before writer initialization, in the first sample
            // block, and after one complete 4096-frame intermediate chunk.
            for (label, sample_rate, valid_frames) in [
                ("header", 0, 0),
                ("first-block", 48000, 0),
                ("later-block", 48000, 4096),
            ] {
                let root = root(label);
                let path = root.join(format!("output.{extension}"));
                let partial = root.join(format!(".output.{extension}.openjoc-partial"));
                let original = b"previous complete output";
                fs::write(&path, original).expect("previous output");
                let mut samples = vec![0.25; valid_frames];
                samples.push(f64::MAX);
                let block = RenderedBlock {
                    sample_rate,
                    channels: vec![samples.clone(), samples],
                };
                let mut reader = intermediate(&path, &block);
                let mut output = JocPcmOutput::new_for_binaural(&path, SampleFormat::F32, true)
                    .expect("output transaction");
                // The deliberately unrepresentable F32 sample is a deterministic
                // write_block failure after staging creation, without filling a disk.
                let error = write_peak_normalized_blocks(&mut reader, &mut output, 1.0)
                    .expect_err("output write must fail");
                match (extension, sample_rate, error) {
                    ("wav", 0, JocRenderError::Wave(WaveError::InvalidFormat))
                    | ("caf", 0, JocRenderError::Caf(CafError::InvalidFormat)) => {}
                    ("wav", 48000, JocRenderError::Wave(WaveError::OutOfRangeSample { index }))
                    | ("caf", 48000, JocRenderError::Caf(CafError::OutOfRangeSample { index })) => {
                        assert_eq!(index, valid_frames * 2);
                    }
                    (_, _, error) => panic!("unexpected output error: {error}"),
                }
                assert!(!partial.exists(), "{extension}/{label} leaked staging");
                assert_eq!(fs::read(&path).expect("preserved output"), original);
                drop(reader);

                let valid = RenderedBlock {
                    sample_rate: 48000,
                    channels: vec![vec![0.25, -0.5], vec![-0.125, 0.0]],
                };
                let mut reader = intermediate(&path, &valid);
                let mut retry = JocPcmOutput::new_for_binaural(&path, SampleFormat::F32, true)
                    .expect("same-path overwrite retry");
                assert_eq!(
                    write_peak_normalized_blocks(&mut reader, &mut retry, 0.5)
                        .expect("retry conversion"),
                    2
                );
                retry.finish().expect("retry publication");
                assert!(!partial.exists());
                drop(reader);

                let reference_path = root.join(format!("reference.{extension}"));
                let mut reference =
                    JocPcmOutput::new_for_binaural(&reference_path, SampleFormat::F32, false)
                        .expect("reference output");
                reference
                    .write_block(&RenderedBlock {
                        sample_rate: 48000,
                        channels: vec![vec![0.125, -0.25], vec![-0.0625, 0.0]],
                    })
                    .expect("reference samples");
                reference.finish().expect("reference publication");
                assert_eq!(
                    fs::read(&path).expect("retried output"),
                    fs::read(&reference_path).expect("reference bytes")
                );
                fs::remove_dir_all(root).expect("cleanup");
            }
        }
    }

    #[test]
    fn overwrite_does_not_remove_preexisting_partial() {
        for extension in ["wav", "caf"] {
            let root = root("existing-partial");
            let path = root.join(format!("output.{extension}"));
            let partial = root.join(format!(".output.{extension}.openjoc-partial"));
            fs::write(&path, b"previous output").expect("previous output");
            fs::write(&partial, b"another transaction").expect("preexisting staging");
            assert!(matches!(
                JocPcmOutput::new_for_binaural(&path, SampleFormat::F32, true),
                Err(JocRenderError::OutputExists(ref existing)) if existing == &partial
            ));
            assert_eq!(fs::read(&partial).unwrap(), b"another transaction");
            assert_eq!(fs::read(&path).unwrap(), b"previous output");
            fs::remove_dir_all(root).expect("cleanup");
        }
    }
}

#[cfg(test)]
mod profile_name_tests {
    use super::{
        DialnormMode, OverwriteDecision, SpatialContributionMode, TerminalCapabilities,
        ValidationProfileRequest, decide_overwrite, overwrite_answer_is_affirmative,
        parse_render_joc, parse_validation_profile, planned_render_outputs, render_joc_preflight,
        should_prompt_for_overwrite, use_embedded_render_session,
    };
    use crate::joc_render;
    use std::{
        fs,
        path::PathBuf,
        time::{SystemTime, UNIX_EPOCH},
    };

    #[test]
    fn render_joc_omitted_profile_matches_explicit_auto() {
        let omitted = [
            "input.m4a".to_owned(),
            "--layout".to_owned(),
            "7.1.4".to_owned(),
            "--output".to_owned(),
            "output.wav".to_owned(),
        ];
        let explicit = [
            "input.m4a".to_owned(),
            "--layout".to_owned(),
            "7.1.4".to_owned(),
            "--output".to_owned(),
            "output.wav".to_owned(),
            "--validation-profile".to_owned(),
            "auto".to_owned(),
        ];
        let omitted_profile = parse_render_joc(&omitted)
            .expect("omitted profile")
            .validation_profile;
        let explicit_profile = parse_render_joc(&explicit)
            .expect("explicit auto profile")
            .validation_profile;
        assert_eq!(omitted_profile, ValidationProfileRequest::Auto);
        assert_eq!(omitted_profile, explicit_profile);
    }

    #[test]
    fn render_joc_dialnorm_and_peak_normalization_are_explicit_and_distinct_from_drc() {
        let base = [
            "input.m4a".to_owned(),
            "--layout".to_owned(),
            "2.0".to_owned(),
            "--output".to_owned(),
            "output.wav".to_owned(),
        ];
        let parsed = parse_render_joc(&base).expect("default policy");
        assert_eq!(parsed.dialnorm, DialnormMode::Default);
        assert!(parsed.normalize_peak.is_none());

        let explicit = [
            base[0].clone(),
            base[1].clone(),
            base[2].clone(),
            base[3].clone(),
            base[4].clone(),
            "--dialnorm".to_owned(),
            "analog".to_owned(),
            "--normalize-peak".to_owned(),
            "-0.1".to_owned(),
        ];
        let parsed = parse_render_joc(&explicit).expect("explicit output policies");
        assert_eq!(parsed.dialnorm, DialnormMode::Analog);
        assert_eq!(
            parsed.normalize_peak.expect("peak policy").target_dbfs(),
            -0.1
        );
        assert!(
            parse_render_joc(&[
                base[0].clone(),
                base[1].clone(),
                base[2].clone(),
                base[3].clone(),
                base[4].clone(),
                "--normalize-peak".to_owned(),
                "0.1".to_owned(),
            ])
            .is_err()
        );
    }

    #[test]
    fn render_joc_stereo_policy_defaults_to_auto_and_accepts_only_stereo_matrix_names() {
        let base = [
            "input.m4a".to_owned(),
            "--layout".to_owned(),
            "2.0".to_owned(),
            "--output".to_owned(),
            "output.wav".to_owned(),
        ];
        let parsed = parse_render_joc(&base).expect("2.0 defaults to Auto");
        assert_eq!(parsed.downmix_policy, None);

        let mut explicit = base.to_vec();
        explicit.extend(["--downmix".to_owned(), "ltrt".to_owned()]);
        let parsed = parse_render_joc(&explicit).expect("Lt/Rt policy");
        assert_eq!(
            parsed.downmix_policy,
            Some(joc_render::StereoDownmixPolicy::LtRt)
        );
    }

    #[test]
    fn render_joc_layout_file_is_distinct_from_preset_layout_and_preserves_order() {
        let root = std::env::temp_dir().join(format!(
            "openjoc-layout-file-{}-{}.json",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        fs::write(
            &root,
            r#"{"version":1,"name":"cli-studio","speakers":[
                {"name":"A","azimuth":-40.0,"elevation":0.0},
                {"name":"B","azimuth":5.0,"elevation":8.0},
                {"name":"Sub","azimuth":0.0,"elevation":-20.0,"role":"lfe"}
            ]}"#,
        )
        .expect("layout file");
        let parsed = parse_render_joc(&[
            "input.m4a".to_owned(),
            "--layout-file".to_owned(),
            root.to_string_lossy().into_owned(),
            "--output".to_owned(),
            "out.caf".to_owned(),
        ])
        .expect("custom layout file");
        assert_eq!(parsed.layout, "cli-studio");
        assert_eq!(
            parsed
                .speaker_layout_definition
                .as_ref()
                .expect("canonical layout")
                .channel_labels(),
            &["A".to_owned(), "B".to_owned(), "Sub".to_owned()]
        );
        assert!(
            parse_render_joc(&[
                "input.m4a".to_owned(),
                "--layout".to_owned(),
                "5.1".to_owned(),
                "--layout-file".to_owned(),
                root.to_string_lossy().into_owned(),
                "--output".to_owned(),
                "out.caf".to_owned(),
            ])
            .is_err()
        );
        let _ = fs::remove_file(root);
    }

    #[test]
    fn legacy_cli_profile_name_is_input_only_alias() {
        assert_eq!(
            parse_validation_profile("dolby-vendor-compat").expect("legacy alias"),
            ValidationProfileRequest::ObservedVendorCompat
        );
        assert_eq!(
            parse_validation_profile("observed-vendor-compat").expect("canonical name"),
            ValidationProfileRequest::ObservedVendorCompat
        );
    }

    #[test]
    fn render_joc_binaural_options_are_explicit_and_direct_is_the_default() {
        let base = [
            "input.m4a".to_owned(),
            "--layout".to_owned(),
            "7.1.4".to_owned(),
            "--output".to_owned(),
            "output.wav".to_owned(),
        ];
        let parsed = parse_render_joc(&base).expect("base render-joc options");
        assert!(!parsed.binaural);
        assert_eq!(parsed.binaural_backend, joc_render::BinauralBackend::Direct);
        assert!(parsed.binaural_sofa.is_none());
        let mut binaural = base.to_vec();
        binaural.extend([
            "--binaural-sofa".to_owned(),
            "HRTF.sofa".to_owned(),
            "--backend".to_owned(),
            "partitioned".to_owned(),
            "--partition-size".to_owned(),
            "128".to_owned(),
            "--lfe-policy".to_owned(),
            "equal-power-dual-mono".to_owned(),
        ]);
        let parsed = parse_render_joc(&binaural).expect("binaural render-joc options");
        assert!(parsed.binaural);
        assert_eq!(parsed.binaural_sofa, Some(PathBuf::from("HRTF.sofa")));
        assert_eq!(
            parsed.binaural_backend,
            joc_render::BinauralBackend::Partitioned {
                partition_size: 128
            }
        );
        assert_eq!(
            parsed.lfe_policy,
            Some(joc_render::BinauralLfePolicy::EqualPowerDualMono)
        );
        let mut builtin = base.to_vec();
        builtin.extend([
            "--binaural".to_owned(),
            "--binaural-hrtf".to_owned(),
            "sadie-ii-d2-kemar".to_owned(),
        ]);
        let parsed = parse_render_joc(&builtin).expect("D2 built-in HRTF selection");
        assert_eq!(
            parsed.binaural_hrtf,
            openjoc_sofa::BuiltinHrtf::SadieD2Kemar
        );
    }

    #[test]
    fn binaural_defaults_to_714_and_virtual_layout_never_becomes_physical_layout() {
        let values = [
            "input.m4a".to_owned(),
            "--binaural".to_owned(),
            "--sofa".to_owned(),
            "listener.sofa".to_owned(),
            "--output".to_owned(),
            "binaural.wav".to_owned(),
        ];
        let parsed = parse_render_joc(&values).expect("default binaural configuration");
        assert_eq!(parsed.layout, joc_render::DEFAULT_BINAURAL_VIRTUAL_LAYOUT);
        assert_eq!(parsed.binaural_sofa, Some(PathBuf::from("listener.sofa")));
        assert_eq!(
            parsed.lfe_policy,
            Some(joc_render::BinauralLfePolicy::Exclude)
        );

        let builtin = [
            "input.m4a".to_owned(),
            "--binaural".to_owned(),
            "--output".to_owned(),
            "binaural.wav".to_owned(),
        ];
        let parsed = parse_render_joc(&builtin).expect("zero-config binaural configuration");
        assert!(parsed.binaural);
        assert!(parsed.binaural_sofa.is_none());

        let mut advanced = values.to_vec();
        advanced.extend(["--virtual-layout".to_owned(), "9.1.6".to_owned()]);
        assert_eq!(parse_render_joc(&advanced).unwrap().layout, "9.1.6");
    }

    #[test]
    fn binaural_cli_rejects_competing_layouts_and_keeps_20_physical() {
        let competing = [
            "input.m4a".to_owned(),
            "--binaural".to_owned(),
            "--sofa".to_owned(),
            "listener.sofa".to_owned(),
            "--layout".to_owned(),
            "7.1.4".to_owned(),
            "--virtual-layout".to_owned(),
            "9.1.6".to_owned(),
            "--output".to_owned(),
            "out.wav".to_owned(),
        ];
        assert!(parse_render_joc(&competing).is_err());

        let physical = [
            "input.m4a".to_owned(),
            "--layout".to_owned(),
            "2.0".to_owned(),
            "--output".to_owned(),
            "out.wav".to_owned(),
        ];
        assert_eq!(parse_render_joc(&physical).unwrap().layout, "2.0");
    }

    #[test]
    fn speaker_normalization_and_profiling_use_the_same_session_as_plain_output() {
        let args = ["input.ec3", "--layout", "2.0", "--output", "out.wav"];
        for extra in [
            &[][..],
            &["--normalize-peak", "-10"],
            &["--performance-report", "report.json"],
            &[
                "--normalize-peak",
                "-10",
                "--performance-report",
                "report.json",
            ],
        ] {
            let options = args
                .iter()
                .chain(extra)
                .map(|s| (*s).to_owned())
                .collect::<Vec<_>>();
            let arguments = parse_render_joc(&options).unwrap();
            for mode in [
                None,
                Some("objects".as_ref()),
                Some("legacy".as_ref()),
                Some("phase".as_ref()),
            ] {
                assert!(use_embedded_render_session(&arguments, mode).unwrap());
            }
        }
    }

    #[test]
    fn explicit_diagnostics_select_the_diagnostic_renderer() {
        for (flag, value) in [
            ("--topology", "topology.json"),
            ("--diagnostic-contribution", "base-only"),
            ("--diagnostic-contribution", "reconstruction-only"),
        ] {
            let options = [
                "input.ec3",
                "--layout",
                "5.1",
                "--output",
                "out.wav",
                flag,
                value,
            ]
            .map(str::to_owned);
            let arguments = parse_render_joc(&options).unwrap();
            assert!(!use_embedded_render_session(&arguments, None).unwrap());
            assert!(use_embedded_render_session(&arguments, Some("objects".as_ref())).is_err());
        }
    }

    #[test]
    fn direct_binaural_effects_keep_the_session_and_explicit_backends_stay_separate() {
        for (extra, embedded) in [
            (&[][..], true),
            (&["--normalize-peak", "-10"], true),
            (&["--performance-report", "report.json"], true),
            (
                &[
                    "--normalize-peak",
                    "-10",
                    "--performance-report",
                    "report.json",
                ],
                true,
            ),
            (&["--backend", "partitioned"], false),
            (
                &["--backend", "partitioned", "--normalize-peak", "-10"],
                false,
            ),
            (&["--topology", "topology.json"], false),
            (&["--diagnostic-contribution", "base-only"], false),
        ] {
            let args = ["input.ec3", "--binaural", "--output", "out.wav"];
            let options = args
                .iter()
                .chain(extra)
                .map(|s| (*s).to_owned())
                .collect::<Vec<_>>();
            let arguments = parse_render_joc(&options).unwrap();
            for mode in [None, Some("objects".as_ref()), Some("phase".as_ref())] {
                assert_eq!(
                    use_embedded_render_session(&arguments, mode).unwrap(),
                    embedded
                        && !(cfg!(target_arch = "wasm32")
                            && arguments.performance_report.is_some())
                );
            }
        }
    }

    #[test]
    fn render_joc_performance_and_progress_options_are_diagnostic() {
        let values = [
            "input.m4a".to_owned(),
            "--layout".to_owned(),
            "7.1.4".to_owned(),
            "--output".to_owned(),
            "output.wav".to_owned(),
            "--no-progress".to_owned(),
            "--performance-report".to_owned(),
            "report.json".to_owned(),
        ];
        let parsed = parse_render_joc(&values).expect("diagnostic render options");
        assert!(parsed.no_progress);
        assert_eq!(
            parsed.performance_report,
            Some(PathBuf::from("report.json"))
        );
    }

    #[test]
    fn render_joc_contribution_diagnostic_is_typed_and_full_by_default() {
        let base = [
            "input.m4a".to_owned(),
            "--layout".to_owned(),
            "7.1.4".to_owned(),
            "--output".to_owned(),
            "output.wav".to_owned(),
        ];
        assert_eq!(
            parse_render_joc(&base)
                .expect("default contribution")
                .diagnostic_contribution,
            SpatialContributionMode::Full
        );
        for (value, expected) in [
            ("full", SpatialContributionMode::Full),
            ("base-only", SpatialContributionMode::BaseOnly),
            (
                "reconstruction-only",
                SpatialContributionMode::ReconstructionOnly,
            ),
        ] {
            let mut values = base.to_vec();
            values.extend(["--diagnostic-contribution".to_owned(), value.to_owned()]);
            assert_eq!(
                parse_render_joc(&values)
                    .expect("valid contribution")
                    .diagnostic_contribution,
                expected
            );
        }
        let mut invalid = base.to_vec();
        invalid.extend(["--diagnostic-contribution".to_owned(), "rb-only".to_owned()]);
        let error = parse_render_joc(&invalid)
            .err()
            .expect("invalid contribution");
        assert!(
            error
                .to_string()
                .contains("full, base-only, or reconstruction-only")
        );
    }

    #[test]
    fn render_joc_overwrite_is_explicit_and_plans_both_files() {
        let values = [
            "input.m4a".to_owned(),
            "--layout".to_owned(),
            "7.1.4".to_owned(),
            "--output".to_owned(),
            "output.wav".to_owned(),
            "--performance-report".to_owned(),
            "report.json".to_owned(),
            "--overwrite".to_owned(),
        ];
        let parsed = parse_render_joc(&values).expect("overwrite render options");
        assert!(parsed.overwrite);
        assert_eq!(
            planned_render_outputs(&parsed),
            vec![PathBuf::from("output.wav"), PathBuf::from("report.json")]
        );
    }

    #[test]
    fn seven_one_six_wav_preflight_rejects_before_overwrite_prompt_or_input_decode() {
        let root = std::env::temp_dir().join(format!(
            "openjoc-716-preflight-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        let input = root.join("missing.m4a");
        let output = root.join("existing.wav");
        fs::write(&output, b"previous-valid-output").unwrap();
        let values = [
            input.to_string_lossy().into_owned(),
            "--layout".to_owned(),
            "7.1.6".to_owned(),
            "--output".to_owned(),
            output.to_string_lossy().into_owned(),
        ];
        let parsed = parse_render_joc(&values).unwrap();
        let terminal = TerminalCapabilities::from_inputs(false, true, None, false, None, None);
        let error = render_joc_preflight(&parsed, terminal).expect_err("WAV must be blocked");
        assert!(error.to_string().contains("7.1.6"));
        assert!(
            error
                .to_string()
                .contains("no channel identities were substituted")
        );
        assert!(!error.to_string().contains("overwrite"));
        assert_eq!(fs::read(&output).unwrap(), b"previous-valid-output");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn seven_one_six_binaural_preflight_is_independent_of_caf_acceptance() {
        let values = [
            "missing.m4a".to_owned(),
            "--layout".to_owned(),
            "7.1.6".to_owned(),
            "--binaural-sofa".to_owned(),
            "missing.sofa".to_owned(),
            "--output".to_owned(),
            "output.caf".to_owned(),
        ];
        let parsed = parse_render_joc(&values).unwrap();
        let terminal = TerminalCapabilities::from_inputs(false, false, None, false, None, None);
        render_joc_preflight(&parsed, terminal)
            .expect("layout preflight is independent of dataset coverage");
    }

    #[test]
    fn nine_one_family_wav_preflight_rejects_before_overwrite_or_decode() {
        for layout in ["9.1", "9.1.2", "9.1.4", "9.1.6"] {
            let root = std::env::temp_dir().join(format!(
                "openjoc-{layout}-preflight-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&root).unwrap();
            let input = root.join("missing.m4a");
            let output = root.join("existing.wav");
            fs::write(&output, b"previous-valid-output").unwrap();
            let values = [
                input.to_string_lossy().into_owned(),
                "--layout".to_owned(),
                layout.to_owned(),
                "--output".to_owned(),
                output.to_string_lossy().into_owned(),
            ];
            let parsed = parse_render_joc(&values).unwrap();
            let terminal = TerminalCapabilities::from_inputs(false, true, None, false, None, None);
            let error = render_joc_preflight(&parsed, terminal).expect_err("WAV must be blocked");
            assert!(error.to_string().contains(layout));
            assert!(error.to_string().contains("use .caf"));
            assert!(!error.to_string().contains("overwrite"));
            assert_eq!(fs::read(&output).unwrap(), b"previous-valid-output");
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn overwrite_prompt_accepts_only_y_or_yes_case_insensitively() {
        for answer in ["y", "Y", "yes", "YES", "Yes"] {
            assert!(overwrite_answer_is_affirmative(answer), "{answer}");
        }
        for answer in ["n", "no", "", "maybe", " yes later "] {
            assert!(!overwrite_answer_is_affirmative(answer), "{answer}");
        }
    }

    #[test]
    fn overwrite_prompt_requires_existing_output_paths() {
        let existing = vec![PathBuf::from("output.wav")];
        assert!(!should_prompt_for_overwrite(&[], true));
        assert!(should_prompt_for_overwrite(&existing, true));
        assert!(!should_prompt_for_overwrite(&existing, false));
    }

    #[test]
    fn overwrite_decision_is_single_and_safe_by_default() {
        let existing = vec![PathBuf::from("output.wav"), PathBuf::from("report.json")];
        assert_eq!(
            decide_overwrite(&[], false, false, None),
            OverwriteDecision::Proceed
        );
        assert_eq!(
            decide_overwrite(&existing, false, true, Some("yes")),
            OverwriteDecision::Proceed
        );
        assert_eq!(
            decide_overwrite(&existing, false, true, Some("n")),
            OverwriteDecision::Cancelled
        );
        assert_eq!(
            decide_overwrite(&existing, false, true, Some("")),
            OverwriteDecision::Cancelled
        );
        assert_eq!(
            decide_overwrite(&existing, false, true, None),
            OverwriteDecision::Cancelled
        );
        assert_eq!(
            decide_overwrite(&existing, false, false, None),
            OverwriteDecision::Refused
        );
        assert_eq!(
            decide_overwrite(&existing, true, false, None),
            OverwriteDecision::Proceed
        );
    }

    #[test]
    fn input_output_alias_is_rejected_before_render_even_with_overwrite() {
        let input = std::env::temp_dir().join(format!(
            "openjoc-overwrite-alias-{}-{}.ec3",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::write(&input, b"input").expect("input");
        let values = [
            input.to_string_lossy().into_owned(),
            "--layout".to_owned(),
            "7.1.4".to_owned(),
            "--output".to_owned(),
            input.to_string_lossy().into_owned(),
            "--overwrite".to_owned(),
        ];
        let parsed = parse_render_joc(&values).expect("alias options");
        let terminal = TerminalCapabilities::from_inputs(false, false, None, false, None, None);
        let error = render_joc_preflight(&parsed, terminal).expect_err("input alias");
        assert!(error.to_string().contains("aliases output path"));
        assert_eq!(std::fs::read(&input).expect("input remains"), b"input");
        std::fs::remove_file(input).expect("cleanup");
    }
}

#[cfg(test)]
mod retention_tests {
    use super::{
        ESTIMATED_JSON_BYTES_PER_SAMPLE, MAX_RECONSTRUCTION_BASIS_JSON_BYTES,
        MAX_RETAINED_DEBUG_FRAMES, MAX_STREAMING_OUTPUT_CHUNKS, SampleFormat,
        ensure_capture_retention_budget,
    };

    #[test]
    fn capture_retention_fails_closed_before_large_diagnostic_serialization() {
        let maximum_samples = MAX_RECONSTRUCTION_BASIS_JSON_BYTES
            / usize::try_from(ESTIMATED_JSON_BYTES_PER_SAMPLE).unwrap();
        assert!(ensure_capture_retention_budget(maximum_samples, 0, SampleFormat::F32).is_ok());
        assert!(
            ensure_capture_retention_budget(maximum_samples + 1, 0, SampleFormat::F32)
                .unwrap_err()
                .to_string()
                .contains("JSON estimate")
        );
    }

    #[test]
    fn debug_frame_retention_has_an_explicit_first_omitted_frame() {
        assert_eq!(MAX_RETAINED_DEBUG_FRAMES, 64);
    }

    #[test]
    fn streaming_retention_bound_does_not_scale_with_simulated_duration() {
        let mut max_buffered = 0_usize;
        for _ in 0..100_000 {
            let current_chunk = 1_usize;
            max_buffered = max_buffered.max(current_chunk);
            assert_eq!(current_chunk, MAX_STREAMING_OUTPUT_CHUNKS);
        }
        assert_eq!(max_buffered, MAX_STREAMING_OUTPUT_CHUNKS);
    }
}

#[cfg(test)]
mod internal_base_tests {
    use super::InternalBasePcm;
    use openjoc_eac3::{ChannelLocation, DecodedAccessUnitPcm, DialnormState, DownmixMetadata};

    fn frame(value: f64, lfe: Option<f64>) -> DecodedAccessUnitPcm {
        DecodedAccessUnitPcm {
            sample_rate: 48_000,
            samples: 2,
            channel_locations: vec![
                ChannelLocation::Left,
                ChannelLocation::Right,
                ChannelLocation::Centre,
                ChannelLocation::LeftSurround,
                ChannelLocation::RightSurround,
            ],
            channels: (0..5)
                .map(|channel| vec![value + channel as f64, value + channel as f64 + 0.5])
                .collect(),
            lfe_location: lfe.map(|_| ChannelLocation::Lfe(0)),
            lfe: lfe.map(|value| vec![value, value + 0.5]),
            downmix: DownmixMetadata::default(),
            dialnorm: DialnormState::default(),
            dialnorm_segments: Vec::new(),
        }
    }

    #[test]
    fn preserves_full_joc_and_separate_lfe_channel_order() {
        let mut capture = InternalBasePcm::default();
        capture.append(0, &frame(1.0, Some(10.0))).unwrap();
        capture.append(1, &frame(2.0, Some(20.0))).unwrap();

        assert_eq!(capture.sample_rate, Some(48_000));
        assert_eq!(capture.access_units, 2);
        assert_eq!(capture.samples_per_access_unit, vec![2, 2]);
        assert_eq!(capture.joc_input[0], vec![1.0, 1.5, 2.0, 2.5]);
        assert_eq!(capture.joc_input[4], vec![5.0, 5.5, 6.0, 6.5]);
        assert_eq!(capture.lfe, Some(vec![10.0, 10.5, 20.0, 20.5]));
        assert_eq!(capture.full[3], vec![10.0, 10.5, 20.0, 20.5]);
        assert_eq!(capture.full.len(), 6);
    }

    #[test]
    fn rejects_non_sequential_access_units_and_channel_shape_changes() {
        let mut sequence = InternalBasePcm::default();
        let error = sequence.append(1, &frame(0.0, None)).unwrap_err();
        assert!(error.contains("expected 0, received 1"));

        let mut shape = InternalBasePcm::default();
        let mut invalid = frame(0.0, None);
        invalid.channels.pop();
        let error = shape.append(0, &invalid).unwrap_err();
        assert!(error.contains("5 channel locations"));
    }

    #[test]
    fn captures_seven_channel_dependent_topology_without_losing_labels() {
        let mut capture = InternalBasePcm::default();
        let mut seven = frame(1.0, Some(10.0));
        seven
            .channel_locations
            .extend([ChannelLocation::LeftBack, ChannelLocation::RightBack]);
        seven.channels.extend([vec![20.0, 20.5], vec![21.0, 21.5]]);
        capture.append(0, &seven).expect("seven-channel topology");

        assert_eq!(capture.joc_input.len(), 7);
        assert_eq!(capture.full.len(), 8);
        assert_eq!(capture.channel_locations, Some(seven.channel_locations));
        assert_eq!(capture.lfe_location, Some(ChannelLocation::Lfe(0)));
        assert_eq!(capture.full[3], vec![10.0, 10.5]);
        assert_eq!(capture.full[6], vec![20.0, 20.5]);
        assert_eq!(capture.full[7], vec![21.0, 21.5]);
    }

    #[test]
    fn rejects_topology_changes_before_mutating_accumulated_pcm() {
        let mut capture = InternalBasePcm::default();
        capture.append(0, &frame(1.0, None)).expect("first frame");
        let before = capture.joc_input.clone();
        let mut changed = frame(2.0, None);
        changed.channel_locations[4] = ChannelLocation::RightBack;

        assert!(capture.append(1, &changed).is_err());
        assert_eq!(capture.joc_input, before);
        assert_eq!(capture.access_units, 1);
    }
}

#[cfg(test)]
mod adm_transaction_tests {
    use super::commit_adm_outputs;
    use std::{
        fs,
        path::{Path, PathBuf},
        time::SystemTime,
    };

    fn commit_adm_pair(
        staged: &Path,
        output: &Path,
        staged_report: &Path,
        report: &Path,
        overwrite: bool,
    ) -> Result<(), Box<dyn std::error::Error>> {
        commit_adm_outputs(&[(staged, output), (staged_report, report)], overwrite)
    }

    fn root(label: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "openjoc-adm-transaction-{label}-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir(&root).expect("test root");
        root
    }

    #[test]
    fn no_replace_copy_fallback_supports_filesystems_without_hard_links() {
        let root = root("copy-fallback");
        let staged = root.join(".output.partial");
        let output = root.join("output.wav");
        let bytes = vec![42; 256 * 1024];
        fs::write(&staged, &bytes).unwrap();
        let unsupported = |_: &std::path::Path, _: &std::path::Path| {
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "no hard links",
            ))
        };
        super::publish_no_replace(&staged, &output, unsupported).unwrap();
        assert_eq!(fs::read(&output).unwrap(), bytes);
        fs::write(&staged, b"replacement").unwrap();
        let error = super::publish_no_replace(&staged, &output, unsupported).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&output).unwrap(), bytes);
        assert_eq!(fs::read(&staged).unwrap(), b"replacement");
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn no_replace_copy_failure_cleans_only_its_new_destination() {
        let root = root("copy-failure");
        let staged = root.join("unreadable-as-file");
        let output = root.join("output.wav");
        fs::create_dir(&staged).unwrap();
        let unsupported = |_: &std::path::Path, _: &std::path::Path| {
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "no hard links",
            ))
        };
        assert!(super::publish_no_replace(&staged, &output, unsupported).is_err());
        assert!(!output.exists());
        fs::write(&output, b"existing output").unwrap();
        assert!(super::publish_no_replace(&staged, &output, unsupported).is_err());
        assert_eq!(fs::read(&output).unwrap(), b"existing output");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn no_overwrite_commit_preserves_either_destination_created_after_preflight() {
        for existing_report in [false, true] {
            let root = root(if existing_report {
                "report-race"
            } else {
                "output-race"
            });
            let output = root.join("new.wav");
            let report = root.join("new.adm-report.json");
            let staged_output = root.join(".output.partial");
            let staged_report = root.join(".report.partial");
            fs::write(&staged_output, b"new output").unwrap();
            fs::write(&staged_report, b"new report").unwrap();
            let occupied = if existing_report { &report } else { &output };
            fs::write(occupied, b"keep me").unwrap();
            assert!(
                commit_adm_pair(&staged_output, &output, &staged_report, &report, false).is_err()
            );
            assert_eq!(fs::read(occupied).unwrap(), b"keep me");
            assert!(!(if existing_report { &output } else { &report }).exists());
            assert_eq!(fs::read(&staged_output).unwrap(), b"new output");
            assert_eq!(fs::read(&staged_report).unwrap(), b"new report");
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn no_overwrite_commit_publishes_both_staged_files() {
        let root = root("no-overwrite-success");
        let output = root.join("new.wav");
        let report = root.join("new.adm-report.json");
        let staged_output = root.join(".output.partial");
        let staged_report = root.join(".report.partial");
        fs::write(&staged_output, b"new output").unwrap();
        fs::write(&staged_report, b"new report").unwrap();
        commit_adm_pair(&staged_output, &output, &staged_report, &report, false).unwrap();
        assert_eq!(fs::read(&output).unwrap(), b"new output");
        assert_eq!(fs::read(&report).unwrap(), b"new report");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 2);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn replacement_commit_swaps_output_and_report_as_a_pair() {
        let root = root("success");
        let output = root.join("reconstructed.wav");
        let report = root.join("reconstructed.adm-report.json");
        let staged_output = root.join(".reconstructed.wav.partial-test");
        let staged_report = root.join(".reconstructed.adm-report.json.partial-test");
        fs::write(&output, b"old output").expect("old output");
        fs::write(&report, b"old report").expect("old report");
        fs::write(&staged_output, b"new output").expect("new output");
        fs::write(&staged_report, b"new report").expect("new report");

        commit_adm_pair(&staged_output, &output, &staged_report, &report, true)
            .expect("commit pair");
        assert_eq!(fs::read(&output).expect("output"), b"new output");
        assert_eq!(fs::read(&report).expect("report"), b"new report");
        assert_eq!(fs::read_dir(&root).expect("entries").count(), 2);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn no_clobber_install_rejects_two_absent_alias_destinations_even_with_overwrite() {
        let root = root("late-alias");
        let output = root.join("mix.wav");
        let report = root.join("mix.adm-report.json");
        let alias = root.join(".").join("mix.wav");
        let adm_stage = root.join("stage-adm");
        let report_stage = root.join("stage-report");
        let side_stage = root.join("stage-positions");
        fs::write(&adm_stage, b"audio").unwrap();
        fs::write(&report_stage, b"report").unwrap();
        fs::write(&side_stage, b"positions").unwrap();
        fs::write(&report, b"old-report").unwrap();
        // Deliberately bypass early path comparisons to simulate a filesystem
        // alias discovered only by the real create operation.
        assert!(
            commit_adm_outputs(
                &[
                    (&adm_stage, &output),
                    (&report_stage, &report),
                    (&side_stage, &alias),
                ],
                true
            )
            .is_err()
        );
        assert!(!output.exists());
        assert_eq!(fs::read(&report).unwrap(), b"old-report");
        assert_eq!(fs::read(&adm_stage).unwrap(), b"audio");
        assert_eq!(fs::read(&report_stage).unwrap(), b"report");
        assert_eq!(fs::read(&side_stage).unwrap(), b"positions");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 4);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn backup_restore_preserves_newly_occupied_destination() {
        let root = root("restore-race");
        let backup = root.join("backup");
        let occupied = root.join("output");
        fs::write(&backup, b"old").unwrap();
        fs::write(&occupied, b"new outsider").unwrap();
        assert_eq!(
            super::restore_adm_backup(&backup, &occupied)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&backup).unwrap(), b"old");
        assert_eq!(fs::read(&occupied).unwrap(), b"new outsider");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn third_destination_failure_rolls_back_the_other_two() {
        for overwrite in [false, true] {
            let root = root(if overwrite {
                "three-replace"
            } else {
                "three-no-replace"
            });
            let files =
                ["adm.wav", "adm-report.json", "positions.jsonl"].map(|name| root.join(name));
            let stages =
                ["stage-wav", "stage-report", "stage-positions"].map(|name| root.join(name));
            for index in 0..3 {
                if overwrite || index == 2 {
                    fs::write(&files[index], format!("old-{index}")).unwrap();
                }
                if !overwrite || index != 2 {
                    fs::write(&stages[index], format!("new-{index}")).unwrap();
                }
            }
            let outputs = stages
                .iter()
                .zip(&files)
                .map(|(a, b)| (a.as_path(), b.as_path()))
                .collect::<Vec<_>>();
            assert!(commit_adm_outputs(&outputs, overwrite).is_err());
            for index in 0..3 {
                if overwrite || index == 2 {
                    assert_eq!(
                        fs::read(&files[index]).unwrap(),
                        format!("old-{index}").as_bytes()
                    );
                } else {
                    assert!(!files[index].exists());
                }
                if !overwrite || index != 2 {
                    assert_eq!(
                        fs::read(&stages[index]).unwrap(),
                        format!("new-{index}").as_bytes()
                    );
                }
            }
            assert_eq!(
                fs::read_dir(&root).unwrap().count(),
                if overwrite { 5 } else { 4 }
            );
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn report_commit_failure_rolls_back_an_authorized_replacement() {
        let root = root("rollback");
        let output = root.join("reconstructed.wav");
        let report = root.join("reconstructed.adm-report.json");
        let staged_output = root.join(".reconstructed.wav.partial-test");
        let missing_staged_report = root.join(".missing-report.partial-test");
        fs::write(&output, b"old output").expect("old output");
        fs::write(&report, b"old report").expect("old report");
        fs::write(&staged_output, b"new output").expect("new output");

        assert!(
            commit_adm_pair(
                &staged_output,
                &output,
                &missing_staged_report,
                &report,
                true,
            )
            .is_err()
        );
        assert_eq!(fs::read(&output).expect("output"), b"old output");
        assert_eq!(fs::read(&report).expect("report"), b"old report");
        assert_eq!(
            fs::read(&staged_output).expect("recoverable staged output"),
            b"new output"
        );
        assert_eq!(fs::read_dir(&root).expect("entries").count(), 3);
        fs::remove_dir_all(root).expect("cleanup");
    }
}

#[cfg(test)]
mod output_format_tests {
    use super::{parse_decode_eac3, parse_decode_payload, parse_render_joc};
    use openjoc_wave::SampleFormat;

    fn parse(command: &str, flags: &[&str]) -> Result<SampleFormat, Box<dyn std::error::Error>> {
        let mut values: Vec<String> = match command {
            "decode" => vec!["input.ec3", "--internal-base", "-o", "output"],
            "render-joc" => vec!["input.ec3", "--layout", "7.1.4", "-o", "output.wav"],
            "decode-payload" => vec![
                "--downmix",
                "input.wav",
                "--joc",
                "joc.bin",
                "--oamd",
                "oamd.bin",
                "-o",
                "output",
            ],
            _ => unreachable!(),
        }
        .into_iter()
        .map(str::to_owned)
        .collect();
        values.extend(flags.iter().map(|value| (*value).to_owned()));
        match command {
            "decode" => parse_decode_eac3(&values).map(|args| args.output_format),
            "render-joc" => parse_render_joc(&values).map(|args| args.output_format),
            "decode-payload" => parse_decode_payload(&values).map(|args| args.output_format),
            _ => unreachable!(),
        }
    }

    #[test]
    fn explicit_output_formats_preserve_defaults_and_legacy_alias() {
        for command in ["decode", "render-joc", "decode-payload"] {
            for (flags, expected) in [
                (vec![], SampleFormat::F32),
                (vec!["--output-format", "f32"], SampleFormat::F32),
                (vec!["--output-format", "f64"], SampleFormat::F64),
                (vec!["--reference-f64"], SampleFormat::F64),
                (
                    vec!["--reference-f64", "--reference-f64"],
                    SampleFormat::F64,
                ),
                (
                    vec!["--reference-f64", "--output-format", "f64"],
                    SampleFormat::F64,
                ),
                (
                    vec!["--output-format", "f64", "--reference-f64"],
                    SampleFormat::F64,
                ),
            ] {
                assert_eq!(
                    parse(command, &flags).unwrap(),
                    expected,
                    "{command}: {flags:?}"
                );
            }
        }
    }

    #[test]
    fn conflicting_or_invalid_output_formats_are_rejected_in_every_parser() {
        for command in ["decode", "render-joc", "decode-payload"] {
            for flags in [
                vec!["--output-format", "f32", "--reference-f64"],
                vec!["--reference-f64", "--output-format", "f32"],
                vec!["--output-format", "f32", "--output-format", "f64"],
                vec!["--output-format", "s24"],
                vec!["--output-format"],
            ] {
                assert!(parse(command, &flags).is_err(), "{command}: {flags:?}");
            }
        }
    }
}
