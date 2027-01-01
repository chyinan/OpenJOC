// pattern: Imperative Shell

use openjoc_container::RawEac3AccessUnit;
use openjoc_inspect::positions::{
    PositionEvent, PositionEventStream, PositionExportStats, export_positions,
};
use std::{
    error::Error,
    fs::{self, File},
    io::{self, BufReader, BufWriter, Write},
    path::Path,
};

// Flat scalar fields in both formats. Order here is the versioned CSV wire order.
const COLUMNS: &[&str] = &[
    "schema_version",
    "au_index",
    "source_order",
    "sample",
    "sample_rate_hz",
    "ramp_duration_samples",
    "object_index",
    "topology_epoch",
    "object_kind",
    "anchor_label",
    "active",
    "coordinate_space",
    "x",
    "y",
    "z",
    "gain_state",
    "gain_db",
    "width",
    "depth",
    "height",
    "screen_anchor",
    "screen_factor",
    "depth_factor",
    "distance_kind",
    "distance_factor",
];

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Format {
    Jsonl,
    Csv,
}

fn csv_cell(out: &mut impl Write, text: &str) -> io::Result<()> {
    if text.contains([',', '"', '\n', '\r']) {
        write!(out, "\"{}\"", text.replace('"', "\"\""))
    } else {
        out.write_all(text.as_bytes())
    }
}

fn write_event(out: &mut impl Write, format: Format, event: &PositionEvent) -> io::Result<()> {
    if format == Format::Jsonl {
        serde_json::to_writer(&mut *out, event)?;
        return writeln!(out);
    }
    let value = serde_json::to_value(event)?;
    for (index, key) in COLUMNS.iter().enumerate() {
        if index != 0 {
            out.write_all(b",")?;
        }
        match value.get(*key) {
            Some(serde_json::Value::Null) => {}
            Some(serde_json::Value::String(s)) => csv_cell(out, s)?,
            Some(value) => write!(out, "{value}")?,
            None => return Err(io::Error::other(format!("missing CSV schema field {key}"))),
        }
    }
    out.write_all(b"\r\n")
}

impl Format {
    pub(crate) fn parse(value: &str) -> Result<Self, Box<dyn Error>> {
        match value {
            "jsonl" => Ok(Self::Jsonl),
            "csv" => Ok(Self::Csv),
            _ => Err(super::usage_error().into()),
        }
    }

    fn header(self, out: &mut impl Write) -> io::Result<()> {
        if self == Self::Csv {
            write!(out, "{}\r\n", COLUMNS.join(","))?;
        }
        Ok(())
    }
}

/// Receives only the raw AUs already visited by compressed ADM preflight;
/// the staged event file is independently serialized from the original OAMD.
pub(crate) struct Sidecar {
    timeline: PositionEventStream,
    out: BufWriter<File>,
    format: Format,
}

impl Sidecar {
    pub(crate) fn new(path: &Path, format: Format) -> io::Result<Self> {
        let mut out = BufWriter::new(File::create_new(path)?);
        if let Err(error) = format.header(&mut out) {
            drop(out);
            let _ = fs::remove_file(path);
            return Err(error);
        }
        Ok(Self {
            timeline: PositionEventStream::default(),
            out,
            format,
        })
    }

    pub(crate) fn push(&mut self, au: &RawEac3AccessUnit) -> io::Result<()> {
        self.timeline.push(&au.bytes, &au.frames, |row| {
            write_event(&mut self.out, self.format, row)
        })
    }

    pub(crate) fn finish(self) -> io::Result<PositionExportStats> {
        let Self {
            timeline,
            mut out,
            format,
        } = self;
        let stats = timeline.finish(|row| write_event(&mut out, format, row))?;
        out.flush()?;
        out.get_ref().sync_all()?;
        Ok(stats)
    }
}

pub fn run(args: &[String]) -> Result<(), Box<dyn Error>> {
    let mut args = args.iter();
    let input = Path::new(
        args.next()
            .filter(|s| !s.starts_with('-'))
            .ok_or_else(super::usage_error)?,
    );
    let (mut output, mut format, mut overwrite) = (None, None, false);
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "-o" | "--output" if output.is_none() => {
                output = Some(Path::new(args.next().ok_or_else(super::usage_error)?));
            }
            "--format" if format.is_none() => {
                format = Some(Format::parse(args.next().ok_or_else(super::usage_error)?)?);
            }
            "--overwrite" => overwrite = true,
            _ => return Err(super::usage_error().into()),
        }
    }
    let output = output.ok_or_else(super::usage_error)?;
    let format = format.unwrap_or(Format::Jsonl);
    let input_file = File::open(input)?;
    if super::paths_alias(input, output)? {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to overwrite the input track",
        )
        .into());
    }
    if !overwrite && output.symlink_metadata().is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "destination exists; use --overwrite",
        )
        .into());
    }
    let staged = super::unique_output_sibling(output, "positions")?;
    let file = File::create_new(&staged)?;
    let result = (|| -> Result<_, Box<dyn Error>> {
        let mut out = BufWriter::new(file);
        format.header(&mut out)?;
        let stats = export_positions(BufReader::new(input_file), |row| {
            write_event(&mut out, format, row)
        })?;
        out.flush()?;
        drop(out);
        if overwrite {
            fs::rename(&staged, output)?;
        } else {
            super::publish_no_replace(&staged, output, |a, b| fs::hard_link(a, b))?;
        }
        Ok(stats)
    })();
    if staged.exists() {
        fs::remove_file(&staged)?;
    }
    warn(&result?);
    Ok(())
}

pub(crate) fn warn(stats: &PositionExportStats) {
    if stats.unresolved_skip_blocks != 0 || stats.opaque_elements != 0 {
        eprintln!(
            "openjoc: {} audio blocks could not be fully inspected for skipfld; {} opaque metadata elements were not interpreted",
            stats.unresolved_skip_blocks, stats.opaque_elements
        );
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn csv_escapes_delimiters_quotes_and_line_breaks() {
        let mut bytes = Vec::new();
        super::csv_cell(&mut bytes, "comma,\"quoted\"\r\nnext").unwrap();
        assert_eq!(bytes, b"\"comma,\"\"quoted\"\"\r\nnext\"");
    }
}
