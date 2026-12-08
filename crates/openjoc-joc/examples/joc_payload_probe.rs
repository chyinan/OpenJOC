//! Parse a stored JOC payload with the strict local grammar.
//!
//! Usage: `joc_payload_probe PAYLOAD.bin`

use openjoc_joc::parse_joc_payload;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args().nth(1).ok_or("usage: joc_payload_probe PAYLOAD.bin")?;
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
            for (index, object) in frame.objects.iter().enumerate().take(2) {
                println!("  object {index}: {object:?}");
            }
        }
        Err(error) => println!("error: {error}"),
    }
    Ok(())
}
