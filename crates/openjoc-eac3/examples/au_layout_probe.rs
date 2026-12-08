//! Layout probe: prints the bit spans a frame seal needs, per dependent frame.
//!
//! Usage: `au_layout_probe FILE.ec3 [MAX_FRAMES]`

use openjoc_eac3::{
    index_syncframes, parse_audio_frame, parse_bsi, parse_first_audio_block_prefix,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let path = args
        .next()
        .ok_or("usage: au_layout_probe FILE.ec3 [MAX_FRAMES]")?;
    let limit: usize = args
        .next()
        .and_then(|value| value.parse().ok())
        .unwrap_or(4);
    let bytes = std::fs::read(&path)?;
    let entries = index_syncframes(&bytes)?;
    println!("frames={} ", entries.len());
    for (index, entry) in entries.iter().take(limit).enumerate() {
        let frame_size = entry.header.frame_size;
        let frame = &bytes[entry.offset..entry.offset + frame_size];
        let bsi = parse_bsi(frame)?;
        let information = parse_audio_frame(frame)?;
        println!(
            "frame {index}: offset={} size={} bsid={} strmtyp={:?} bsi_end={}",
            entry.offset,
            frame_size,
            bsi.bitstream_id,
            bsi.header.stream_type,
            information.audio_blocks_offset_bits
        );
        let prefix = parse_first_audio_block_prefix(frame)?;
        println!(
            "  block 0: skip_start={:?} skip_end={} has_skip={:?}",
            prefix.skip_field_start_offset_bits,
            prefix.next_offset_bits,
            prefix.skip_field.is_some()
        );
    }
    Ok(())
}
