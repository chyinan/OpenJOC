// pattern: Mixed (unavoidable)
// Reason: integration tests generate deterministic fixtures and render real files.
use openjoc_render_scene::{RESULT_SCHEMA, RenderBackend, RenderRequest, SCENE_SCHEMA, render};
use openjoc_sofa::{SofaLoadLimits, parse_simple_free_field_hrir};
use openjoc_wave::{Clipping, Dither, SampleFormat, WaveEncodeOptions, WaveWriter};
use std::{fs, path::Path, path::PathBuf};

#[test]
fn relative_scene_paths_resolve_sources_and_render_identically() {
    const CHILD: &str = "OPENJOC_SCENE_PATH_TEST_CHILD";
    if std::env::var_os(CHILD).is_none() {
        // Isolate the working directory in a subprocess so parallel tests are unaffected.
        let root = temp_root();
        fs::create_dir_all(&root).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "relative_scene_paths_resolve_sources_and_render_identically",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .current_dir(&root)
            .output()
            .unwrap();
        fs::remove_dir_all(root).unwrap();
        assert!(
            output.status.success(),
            "child test failed:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let root = std::env::current_dir().unwrap();
    let sofa_bytes = sofa_fixture();
    let direction = parse_simple_free_field_hrir(&sofa_bytes, SofaLoadLimits::default())
        .unwrap()
        .bank
        .entries()[0]
        .direction();
    fs::write("listener.sofa", sofa_bytes).unwrap();
    let scene_json = format!(
        r#"{{"schema":"{SCENE_SCHEMA}","sample_rate_hz":48000,"source_semantics":"explicit_spatial_sources","sources":[{{"id":"voice","input_wav":"audio/source.wav","position":{{"x":{},"y":{},"z":{}}},"gain":1.0}}]}}"#,
        direction[0], direction[1], direction[2]
    );
    for directory in [&root, &root.join("nested")] {
        fs::create_dir_all(directory.join("audio")).unwrap();
        write_pcm16_mono(&directory.join("audio/source.wav"), 48_000, &[0.25]);
        fs::write(directory.join("scene.json"), &scene_json).unwrap();
    }
    let mut output_hashes = Vec::new();
    for (index, scene_path) in [
        PathBuf::from("scene.json"),
        PathBuf::from("./scene.json"),
        root.join("scene.json"),
        PathBuf::from("nested/scene.json"),
    ]
    .into_iter()
    .enumerate()
    {
        let (_, sources, _) = openjoc_render_scene::load_scene(
            &scene_path,
            openjoc_render_scene::RenderSceneLoadLimits::default(),
        )
        .unwrap();
        let expected_root = if index == 3 {
            root.join("nested")
        } else {
            root.clone()
        };
        assert_eq!(
            sources,
            [expected_root
                .join("audio/source.wav")
                .canonicalize()
                .unwrap()]
        );
        let result = render(&RenderRequest {
            scene_path,
            sofa_path: PathBuf::from("listener.sofa"),
            output_dir: root.join(format!("output-{index}")),
            backend: RenderBackend::Direct,
            block_size: 2,
        })
        .unwrap();
        assert_eq!(result.output_sample_count, 3);
        output_hashes.push(result.output_sha256);
    }
    assert!(output_hashes.windows(2).all(|pair| pair[0] == pair[1]));
}

#[test]
fn render_outputs_with_same_stem_do_not_share_staging_directories() {
    let root = temp_root();
    fs::create_dir_all(&root).unwrap();
    let sofa_bytes = sofa_fixture();
    let direction = parse_simple_free_field_hrir(&sofa_bytes, SofaLoadLimits::default())
        .unwrap()
        .bank
        .entries()[0]
        .direction();
    let sofa_path = root.join("listener.sofa");
    fs::write(&sofa_path, sofa_bytes).unwrap();
    write_pcm16_mono(&root.join("source.wav"), 48_000, &[0.25]);
    let scene_path = root.join("scene.json");
    fs::write(
        &scene_path,
        format!(
            r#"{{"schema":"{SCENE_SCHEMA}","sample_rate_hz":48000,"source_semantics":"explicit_spatial_sources","sources":[{{"id":"voice","input_wav":"source.wav","position":{{"x":{},"y":{},"z":{}}},"gain":1.0}}]}}"#,
            direction[0], direction[1], direction[2]
        ),
    )
    .unwrap();

    let first_path = root.join("mix.staging");
    let second_path = root.join("mix.v2");
    let render_to = |output_dir| {
        render(&RenderRequest {
            scene_path: scene_path.clone(),
            sofa_path: sofa_path.clone(),
            output_dir,
            backend: RenderBackend::Direct,
            block_size: 2,
        })
        .unwrap()
    };
    let first = render_to(first_path.clone());
    fs::write(first_path.join("keep.txt"), b"existing output").unwrap();
    let second = render_to(second_path.clone());

    assert_eq!(first.output_sha256, second.output_sha256);
    assert_eq!(
        fs::read(first_path.join("binaural.wav")).unwrap(),
        fs::read(second_path.join("binaural.wav")).unwrap()
    );
    assert!(first_path.join("render.json").is_file());
    assert!(second_path.join("render.json").is_file());
    assert_eq!(
        fs::read(first_path.join("keep.txt")).unwrap(),
        b"existing output"
    );
    assert_eq!(fs::read_dir(&root).unwrap().count(), 5);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn direct_and_partitioned_render_same_scene_with_complete_tail() {
    let root = temp_root();
    fs::create_dir_all(&root).unwrap();
    let source = root.join("source.wav");
    let sofa = root.join("listener.sofa");
    let scene = root.join("scene.json");
    write_pcm16_mono(&source, 48_000, &[0.25, -0.5, 0.75, -0.25, 0.125]);
    let sofa_bytes = sofa_fixture();
    let direction = parse_simple_free_field_hrir(&sofa_bytes, SofaLoadLimits::default())
        .unwrap()
        .bank
        .entries()[0]
        .direction();
    fs::write(&sofa, sofa_bytes).unwrap();
    fs::write(
        &scene,
        format!(
            r#"{{"schema":"{SCENE_SCHEMA}","sample_rate_hz":48000,"source_semantics":"explicit_spatial_sources","sources":[{{"id":"voice","input_wav":"source.wav","start_sample":2,"position":{{"x":{},"y":{},"z":{}}},"gain":1.0}}]}}"#,
            direction[0], direction[1], direction[2]
        ),
    )
    .unwrap();

    let direct_dir = root.join("direct");
    let direct_repeat_dir = root.join("direct-repeat");
    let partitioned_dir = root.join("partitioned");
    let direct = render(&RenderRequest {
        scene_path: scene.clone(),
        sofa_path: sofa.clone(),
        output_dir: direct_dir.clone(),
        backend: RenderBackend::Direct,
        block_size: 2,
    })
    .unwrap();
    let direct_repeat = render(&RenderRequest {
        scene_path: scene.clone(),
        sofa_path: sofa.clone(),
        output_dir: direct_repeat_dir.clone(),
        backend: RenderBackend::Direct,
        block_size: 3,
    })
    .unwrap();
    let partitioned = render(&RenderRequest {
        scene_path: scene,
        sofa_path: sofa,
        output_dir: partitioned_dir.clone(),
        backend: RenderBackend::Partitioned { partition_size: 4 },
        block_size: 99,
    })
    .unwrap();

    assert_eq!(direct.schema, RESULT_SCHEMA);
    for (result, dir) in [(&direct, &direct_dir), (&partitioned, &partitioned_dir)] {
        assert_eq!(result.product_version, env!("CARGO_PKG_VERSION"));
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.join("render.json")).unwrap()).unwrap();
        assert_eq!(manifest["product_version"], result.product_version);
    }
    assert_eq!(direct.output_sample_count, 9); // start 2 + 5 input + 2-tap tail
    assert_eq!(
        direct.output_sample_count,
        direct_repeat.output_sample_count
    );
    assert_eq!(direct.output_sample_count, partitioned.output_sample_count);
    assert_eq!(direct.output_sha256, direct_repeat.output_sha256);
    assert_eq!(direct.tail_samples, 2);
    assert_eq!(partitioned.tail_samples, 2);
    assert_eq!(direct.sources[0].sample_count, 5);
    assert_eq!(direct.sources[0].start_sample, 2);

    let direct_samples = read_f32_stereo(&direct_dir.join("binaural.wav"));
    let partitioned_samples = read_f32_stereo(&partitioned_dir.join("binaural.wav"));
    assert_eq!(direct_samples.len(), partitioned_samples.len());
    assert!(
        direct_samples
            .iter()
            .zip(partitioned_samples)
            .all(|(a, b)| (a - b).abs() < 1.0e-5)
    );
    assert!(direct_dir.join("render.json").is_file());
    assert!(direct_dir.join("binaural.wav").is_file());
    assert!(!root.join("direct.staging").exists());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn extensible_mono_source_is_bit_identical_to_legacy_header() {
    let root = temp_root();
    fs::create_dir_all(&root).unwrap();
    let source = root.join("source.wav");
    let scene = root.join("scene.json");
    let sofa = root.join("listener.sofa");
    let sofa_bytes = sofa_fixture();
    let direction = parse_simple_free_field_hrir(&sofa_bytes, SofaLoadLimits::default())
        .unwrap()
        .bank
        .entries()[0]
        .direction();
    fs::write(&sofa, sofa_bytes).unwrap();
    fs::write(
        &scene,
        format!(
            r#"{{"schema":"{SCENE_SCHEMA}","sample_rate_hz":48000,"source_semantics":"explicit_spatial_sources","sources":[{{"id":"voice","input_wav":"source.wav","start_sample":1,"position":{{"x":{},"y":{},"z":{}}},"gain":1.0}}]}}"#,
            direction[0], direction[1], direction[2]
        ),
    )
    .unwrap();

    for (format_index, sample_format) in [SampleFormat::S24, SampleFormat::F32]
        .into_iter()
        .enumerate()
    {
        let options = WaveEncodeOptions {
            sample_format,
            clipping: Clipping::Reject,
            dither: Dither::None,
        };
        for (backend_index, backend) in [
            RenderBackend::Direct,
            RenderBackend::Partitioned { partition_size: 4 },
        ]
        .into_iter()
        .enumerate()
        {
            let mut outputs = Vec::new();
            for extensible in [false, true] {
                let file = fs::File::create(&source).unwrap();
                let mut writer = if extensible {
                    WaveWriter::new_with_speaker_mask(file, 48_000, 1, options, 0x4).unwrap()
                } else {
                    WaveWriter::new(file, 48_000, 1, options).unwrap()
                };
                writer
                    .write_channels(&[&[0.25, -0.5, 0.75, -0.25, 0.125, -0.125]])
                    .unwrap();
                let _ = writer.finish().unwrap();
                let output_dir =
                    root.join(format!("out-{format_index}-{backend_index}-{extensible}"));
                let result = render(&RenderRequest {
                    scene_path: scene.clone(),
                    sofa_path: sofa.clone(),
                    output_dir: output_dir.clone(),
                    backend,
                    block_size: 3,
                })
                .unwrap();
                assert_eq!(result.scene_input_length, 7);
                assert_eq!(result.tail_samples, 2);
                assert_eq!(result.output_sample_count, 9);
                outputs.push(fs::read(output_dir.join("binaural.wav")).unwrap());
            }
            assert_eq!(outputs[0], outputs[1]);
        }
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn scene_unknown_fields_and_parent_paths_are_rejected() {
    let root = temp_root();
    fs::create_dir_all(&root).unwrap();
    let path = root.join("scene.json");
    fs::write(
        &path,
        format!(
            r#"{{"schema":"{SCENE_SCHEMA}","sample_rate_hz":48000,"source_semantics":"explicit_spatial_sources","unexpected":true,"sources":[]}}"#
        ),
    )
    .unwrap();
    assert!(
        openjoc_render_scene::load_scene(
            &path,
            openjoc_render_scene::RenderSceneLoadLimits::default()
        )
        .is_err()
    );
    fs::write(
        &path,
        format!(
            r#"{{"schema":"{SCENE_SCHEMA}","sample_rate_hz":48000,"source_semantics":"explicit_spatial_sources","sources":[{{"id":"x","input_wav":"../source.wav","position":{{"x":0,"y":1,"z":0}},"gain":1}}]}}"#
        ),
    )
    .unwrap();
    assert!(
        openjoc_render_scene::load_scene(
            &path,
            openjoc_render_scene::RenderSceneLoadLimits::default()
        )
        .is_err()
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn converted_sofa_delay_is_included_in_both_backend_reports() {
    let root = temp_root();
    fs::create_dir_all(&root).unwrap();
    write_pcm16_mono(&root.join("source.wav"), 48_000, &[0.25, -0.5]);
    let bytes = sofa_fixture_with_rate(24_000.0);
    let loaded = parse_simple_free_field_hrir(&bytes, SofaLoadLimits::default()).unwrap();
    let direction = loaded.bank.entries()[0].direction();
    fs::write(root.join("listener.sofa"), bytes).unwrap();
    fs::write(root.join("scene.json"),format!(
        r#"{{"schema":"{SCENE_SCHEMA}","sample_rate_hz":48000,"source_semantics":"explicit_spatial_sources","sources":[{{"id":"voice","input_wav":"source.wav","position":{{"x":{},"y":{},"z":{}}},"gain":1.0}}]}}"#,
        direction[0],direction[1],direction[2],
    )).unwrap();
    for (name, backend, latency) in [
        ("direct", RenderBackend::Direct, 33),
        (
            "partitioned",
            RenderBackend::Partitioned { partition_size: 4 },
            37,
        ),
    ] {
        let result = render(&RenderRequest {
            scene_path: root.join("scene.json"),
            sofa_path: root.join("listener.sofa"),
            output_dir: root.join(name),
            backend,
            block_size: 2,
        })
        .unwrap();
        assert_eq!(result.algorithmic_latency_samples, latency);
        assert_eq!(result.sofa_sample_rate_hz, 24_000);
        assert_eq!(result.output_sample_count, 71);
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn empty_source_reports_only_frames_actually_written() {
    let root = temp_root();
    fs::create_dir_all(&root).unwrap();
    write_pcm16_mono(&root.join("source.wav"), 48_000, &[]);
    let bytes = sofa_fixture();
    let direction = parse_simple_free_field_hrir(&bytes, SofaLoadLimits::default())
        .unwrap()
        .bank
        .entries()[0]
        .direction();
    fs::write(root.join("listener.sofa"), bytes).unwrap();
    fs::write(root.join("scene.json"), format!(
        r#"{{"schema":"{SCENE_SCHEMA}","sample_rate_hz":48000,"source_semantics":"explicit_spatial_sources","sources":[{{"id":"empty","input_wav":"source.wav","position":{{"x":{},"y":{},"z":{}}},"gain":1.0}}]}}"#,
        direction[0], direction[1], direction[2],
    )).unwrap();
    for (name, backend) in [
        ("direct", RenderBackend::Direct),
        (
            "partitioned",
            RenderBackend::Partitioned { partition_size: 4 },
        ),
    ] {
        let result = render(&RenderRequest {
            scene_path: root.join("scene.json"),
            sofa_path: root.join("listener.sofa"),
            output_dir: root.join(name),
            backend,
            block_size: 2,
        })
        .unwrap();
        assert_eq!(result.hrir_max_tap_count, 3);
        assert_eq!(result.scene_input_length, 0);
        assert_eq!(result.tail_samples, 0);
        assert_eq!(result.output_sample_count, 0);
        assert_eq!(
            read_f32_stereo(&root.join(name).join("binaural.wav")),
            [] as [f32; 0]
        );
    }
    fs::remove_dir_all(root).unwrap();
}

fn temp_root() -> PathBuf {
    std::env::temp_dir().join(format!(
        "openjoc-render-scene-test-{}-{}",
        std::process::id(),
        std::thread::current().name().unwrap_or("test")
    ))
}

fn write_pcm16_mono(path: &Path, rate: u32, samples: &[f64]) {
    let mut data = Vec::with_capacity(samples.len() * 2);
    for &sample in samples {
        data.extend_from_slice(&((sample.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
    }
    let riff_size = 36 + data.len() as u32;
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&riff_size.to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&rate.to_le_bytes());
    wav.extend_from_slice(&(rate * 2).to_le_bytes());
    wav.extend_from_slice(&2_u16.to_le_bytes());
    wav.extend_from_slice(&16_u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
    wav.extend_from_slice(&data);
    fs::write(path, wav).unwrap();
}

fn read_f32_stereo(path: &Path) -> Vec<f32> {
    let bytes = fs::read(path).unwrap();
    let data_len = u32::from_le_bytes(bytes[40..44].try_into().unwrap()) as usize;
    bytes[44..44 + data_len]
        .chunks_exact(4)
        .map(|chunk| f32::from_le_bytes(chunk.try_into().unwrap()))
        .collect()
}

fn sofa_fixture() -> Vec<u8> {
    sofa_fixture_with_rate(48_000.0)
}

fn sofa_fixture_with_rate(rate: f64) -> Vec<u8> {
    let dimensions = vec![("M", 1usize), ("R", 2), ("N", 3), ("C", 3), ("One", 1)];
    let dim_id = |name: &str| dimensions.iter().position(|(n, _)| *n == name).unwrap();
    let mut variables = vec![
        Var::new(
            "Data.IR",
            vec![dim_id("M"), dim_id("R"), dim_id("N")],
            &[1.0, 0.5, 0.0, 0.25, 0.0, 0.0],
        ),
        Var::new("Data.SamplingRate", vec![dim_id("One")], &[rate])
            .attr(text_attr("Units", "hertz")),
        Var::new("Data.Delay", vec![dim_id("R")], &[0.0, 0.0]).attr(text_attr("Units", "samples")),
        Var::new(
            "SourcePosition",
            vec![dim_id("M"), dim_id("C")],
            &[0.0, 0.0, 1.0],
        )
        .attrs(vec![
            text_attr("Type", "spherical"),
            text_attr("Units", "degree, degree, metre"),
        ]),
        Var::new("ListenerPosition", vec![dim_id("C")], &[0.0, 0.0, 0.0]).attrs(vec![
            text_attr("Type", "cartesian"),
            text_attr("Units", "metre"),
        ]),
        Var::new("ListenerView", vec![dim_id("C")], &[0.0, 1.0, 0.0]).attrs(vec![
            text_attr("Type", "cartesian"),
            text_attr("Units", "metre"),
        ]),
        Var::new("ListenerUp", vec![dim_id("C")], &[0.0, 0.0, 1.0]).attrs(vec![
            text_attr("Type", "cartesian"),
            text_attr("Units", "metre"),
        ]),
        Var::new(
            "ReceiverPosition",
            vec![dim_id("R"), dim_id("C")],
            &[0.0, -0.1, 0.0, 0.0, 0.1, 0.0],
        )
        .attrs(vec![
            text_attr("Type", "cartesian"),
            text_attr("Units", "metre"),
        ]),
        Var::new("EmitterPosition", vec![dim_id("C")], &[0.0, 0.0, 0.0]).attrs(vec![
            text_attr("Type", "cartesian"),
            text_attr("Units", "metre"),
        ]),
    ];
    let globals = vec![
        text_attr("Conventions", "SOFA"),
        text_attr("SOFAConventions", "SimpleFreeFieldHRIR"),
        text_attr("SOFAConventionsVersion", "1.2"),
        text_attr("DataType", "FIR"),
        text_attr("RoomType", "free field"),
        text_attr("License", "Apache-2.0 project-owned synthetic data"),
    ];
    cdf1(&dimensions, &globals, &mut variables)
}

#[derive(Clone)]
struct Attr {
    name: String,
    value: String,
}
fn text_attr(name: &str, value: &str) -> Attr {
    Attr {
        name: name.into(),
        value: value.into(),
    }
}
struct Var {
    name: &'static str,
    dims: Vec<usize>,
    data: Vec<u8>,
    attrs: Vec<Attr>,
}
impl Var {
    fn new(name: &'static str, dims: Vec<usize>, values: &[f64]) -> Self {
        Self {
            name,
            dims,
            data: values.iter().flat_map(|v| v.to_be_bytes()).collect(),
            attrs: Vec::new(),
        }
    }
    fn attr(mut self, attr: Attr) -> Self {
        self.attrs.push(attr);
        self
    }
    fn attrs(mut self, attrs: Vec<Attr>) -> Self {
        self.attrs.extend(attrs);
        self
    }
}
fn cdf1(dimensions: &[(&str, usize)], globals: &[Attr], variables: &mut [Var]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"CDF\x01");
    put_u32(&mut out, 0);
    put_u32(&mut out, 10);
    put_u32(&mut out, dimensions.len() as u32);
    for (name, len) in dimensions {
        put_string(&mut out, name);
        put_u32(&mut out, *len as u32);
    }
    put_attrs(&mut out, globals);
    put_u32(&mut out, 11);
    put_u32(&mut out, variables.len() as u32);
    let mut begins = Vec::new();
    for var in variables.iter() {
        put_string(&mut out, var.name);
        put_u32(&mut out, var.dims.len() as u32);
        for dim in &var.dims {
            put_u32(&mut out, *dim as u32);
        }
        put_attrs(&mut out, &var.attrs);
        put_u32(&mut out, 6);
        let padded = (var.data.len() + 3) & !3;
        put_u32(&mut out, padded as u32);
        begins.push(out.len());
        put_u32(&mut out, 0);
    }
    out.resize((out.len() + 3) & !3, 0);
    let mut cursor = out.len();
    for (i, var) in variables.iter().enumerate() {
        let begin = cursor as u32;
        out[begins[i]..begins[i] + 4].copy_from_slice(&begin.to_be_bytes());
        out.extend_from_slice(&var.data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
        cursor = out.len();
    }
    out
}
fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_be_bytes());
}
fn put_string(out: &mut Vec<u8>, value: &str) {
    put_u32(out, value.len() as u32);
    out.extend_from_slice(value.as_bytes());
    while out.len() % 4 != 0 {
        out.push(0);
    }
}
fn put_attrs(out: &mut Vec<u8>, attrs: &[Attr]) {
    if attrs.is_empty() {
        put_u32(out, 0);
        return;
    }
    put_u32(out, 12);
    put_u32(out, attrs.len() as u32);
    for attr in attrs {
        put_string(out, &attr.name);
        put_u32(out, 2);
        put_u32(out, attr.value.len() as u32);
        out.extend_from_slice(attr.value.as_bytes());
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
}
