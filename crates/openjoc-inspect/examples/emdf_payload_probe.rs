//! Print the EMDF payload chain and parse the OAMD payload under both profiles.
//!
//! Usage: `emdf_payload_probe FILE.ec3 [AU_INDEX]`

use openjoc_eac3::{group_access_units, index_syncframes, inspect_skip_field_carriers};
use openjoc_emdf::{CarrierClassification, parse_emdf_sync_with_bit_trace};
use openjoc_oamd::{OamdDecoderConfig, OamdParseProfile, parse_oamd_payload_with_profile};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let path = args.next().ok_or("usage: emdf_payload_probe FILE [AU]")?;
    let au: usize = args
        .next()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let bytes = std::fs::read(&path)?;
    let entries = index_syncframes(&bytes)?;
    let units = group_access_units(&entries)?;
    let unit = units.get(au).ok_or("access unit out of range")?;
    let entry = &entries[unit.first_frame + unit.frame_count - 1];
    let frame = &bytes[entry.offset..entry.offset + entry.header.frame_size];
    let inspection = inspect_skip_field_carriers(frame);
    inspection.traversal.as_ref().map_err(Clone::clone)?;
    let (fields, classification) = inspection
        .carriers()
        .find(|(_, class)| !matches!(class, CarrierClassification::NonEmdf))
        .ok_or("no EMDF skip field in this frame")?;
    match classification {
        CarrierClassification::Malformed(error) => return Err(error.into()),
        CarrierClassification::TrailingData { .. } => return Err("trailing data after EMDF".into()),
        _ => {}
    }
    let bytes: Vec<_> = fields
        .iter()
        .flat_map(|field| field.bytes.iter().copied())
        .collect();
    let trace = parse_emdf_sync_with_bit_trace(&bytes)?;
    for span in &trace.payloads {
        println!(
            "  trace id={} body={}..{} size_field={}..{}",
            span.payload_id,
            span.payload_body_start_bit,
            span.payload_body_end_bit,
            span.payload_size_start_bit,
            span.payload_size_end_bit
        );
    }
    let container = trace.parsed.container;
    println!(
        "container version={} key_id={} payloads={} bytes={}",
        container.version,
        container.key_id,
        container.payloads.len(),
        bytes.len()
    );
    for payload in &container.payloads {
        println!(
            "  payload id={} group={:?} bytes={}",
            payload.id,
            payload.config.group_id,
            payload.data.len()
        );
        if let Some(dir) = std::env::var_os("JOC_DUMP_PAYLOADS") {
            let target = std::path::Path::new(&dir).join(format!("payload_{}.bin", payload.id));
            let _ = std::fs::create_dir_all(std::path::Path::new(&dir));
            let _ = std::fs::write(target, &payload.data);
        }
        if payload.id == 11 {
            for (name, profile) in [
                ("vendor-compat", OamdParseProfile::ObservedVendorCompat),
                ("etsi-strict", OamdParseProfile::EtsiStrict),
            ] {
                match parse_oamd_payload_with_profile(
                    &payload.data,
                    OamdDecoderConfig::default(),
                    profile,
                    payload.id,
                ) {
                    Ok(parsed) => {
                        println!(
                            "    {name}: ok elements={} objects={}",
                            parsed.elements.len(),
                            parsed.object_classes.len()
                        );
                        for element in parsed.elements.iter().take(1) {
                            println!("      element: {element:?}");
                        }
                    }
                    Err(error) => println!("    {name}: error {error}"),
                }
            }
        }
    }
    println!(
        "protection primary={:?} secondary={:?}",
        container.protection.primary, container.protection.secondary
    );
    Ok(())
}
