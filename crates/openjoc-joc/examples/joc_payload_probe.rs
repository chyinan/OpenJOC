//! Parse a stored JOC payload with the strict local grammar.
//!
//! Usage: `joc_payload_probe PAYLOAD.bin`

use openjoc_joc::parse_joc_payload;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args()
        .nth(1)
        .ok_or("usage: joc_payload_probe PAYLOAD.bin")?;
    let bytes = std::fs::read(&path)?;
    match parse_joc_payload(&bytes) {
        Ok(frame) => {
            println!(
                "ok downmix_index={} channel_count={} object_count={} extension_index={} objects={}",
                frame.header.downmix_index,
                frame.header.channel_count,
                frame.header.object_count,
                frame.header.extension_index,
                frame.objects.len()
            );
            let mut nonzero = 0usize;
            let mut total = 0usize;
            for object in &frame.objects {
                for point in &object.data_points {
                    if let openjoc_joc::JocPayloadData::Full { matrix_symbols } = &point.payload {
                        for row in matrix_symbols {
                            for code in row {
                                total += 1;
                                if code.symbol != 0 {
                                    nonzero += 1;
                                }
                            }
                        }
                    }
                }
            }
            println!("  nonzero symbols {nonzero} of {total}");
        }
        Err(error) => println!("error: {error}"),
    }
    Ok(())
}
