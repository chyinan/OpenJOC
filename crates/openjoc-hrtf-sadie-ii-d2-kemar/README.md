# openjoc-hrtf-sadie-ii-d2-kemar

SADIE II D2 / KEMAR built-in HRTF resource used by OpenJOC.

`openjoc-sofa`, `openjoc-api`, and `openjoc-cli` enable this crate through the default `embedded-builtin-hrtf` feature. Turning that feature off does not download or compile this archive. The crate does not contain the original `.ojhrtf` file. Its `assets/distribution.bin` keeps the file header, the payload header, and every direction record's non-FIR bytes, and stores the FIR taps as exact signed 24-bit byte planes. The build restores the original bytes for the existing parser.

## Source and license

- Dataset: SADIE II Database, D2 / KEMAR, University of York Audio Lab
- Record: <https://zenodo.org/records/10886409>
- DOI: <https://doi.org/10.5281/zenodo.10886409> and associated paper <https://doi.org/10.3390/app8112029>
- Upstream file: <https://sofacoustics.org/data/database/sadie/D2_48K_24bit_256tap_FIR_SOFA.sofa>
- License: Apache-2.0. Retain the University of York / SADIE II attribution.
- OpenJOC asset: `sadie-ii-d2-kemar.ojhrtf`, 18,374,724 bytes
- SHA-256: `b2f42ca2ce9ef2dfa7e3eff263543c4f306d0ac95bd684cf5ca344c88d6bd461`

OpenJOC's preparation converts the HDF5 SOFA file to its `.ojhrtf` v2 record table and keeps the same 15 exact virtual-speaker aliases as D1. It does not EQ, resample, or quantize the measurements. This package adds only the lossless transport encoding above.

Install the decoder with `cargo install openjoc-cli --locked`. Add the library with `cargo add openjoc-api`.
