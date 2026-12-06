# openjoc-hrtf-distribution

Lossless packer for OpenJOC's built-in `.ojhrtf` v2 resources.

The published data crates store each file header and every direction record's non-FIR bytes unchanged. FIR taps that are exact signed 24-bit fixed-point values are stored as separate low, middle, and high byte planes so the crate archive compresses. A coefficient that cannot be represented exactly is rejected. The build of each data crate restores the original `.ojhrtf` bytes before the existing parser runs.

This crate is the packer used to produce those archives. Playback uses `openjoc-cli` and `openjoc-api`.
