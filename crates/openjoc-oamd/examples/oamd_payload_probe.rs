//! Parse a stored OAMD payload and print its element structure.
//!
//! Usage: `oamd_payload_probe PAYLOAD_11.bin [profile]`

use openjoc_oamd::{OamdDecoderConfig, OamdParseProfile, parse_oamd_payload_with_profile};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let path = args
        .next()
        .ok_or("usage: oamd_payload_probe PAYLOAD.bin [profile]")?;
    let strict = args.next().is_some_and(|value| value == "strict");
    let bytes = std::fs::read(&path)?;
    let profile = if strict {
        OamdParseProfile::EtsiStrict
    } else {
        OamdParseProfile::ObservedVendorCompat
    };
    match parse_oamd_payload_with_profile(&bytes, OamdDecoderConfig::default(), profile, 11) {
        Ok(parsed) => {
            println!(
                "ok elements={} objects={}",
                parsed.elements.len(),
                parsed.object_classes.len()
            );
            for element in &parsed.elements {
                if let openjoc_oamd::OamdElement::Objects(objects) = &element.element {
                    println!("  timing: {:?}", objects.timing);
                    println!("  groups: {}", objects.objects.len());
                    for (index, group) in objects.objects.iter().enumerate().take(2) {
                        println!("  group {index} updates: {}", group.len());
                    }
                } else {
                    println!("  element id={} (not objects)", element.id);
                }
            }
        }
        Err(error) => println!("error: {error}"),
    }
    Ok(())
}
