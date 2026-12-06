# openjoc-hrtf-sadie-ii-d1-ku100

SADIE II D1 / Neumann KU100 built-in HRTF resource used by OpenJOC.

`openjoc-sofa`, `openjoc-api`, and `openjoc-cli` enable this crate through the default `embedded-builtin-hrtf` feature. Turning that feature off does not download or compile this archive. The crate does not contain the original `.ojhrtf` file. Its `assets/distribution.bin` keeps the file header, the payload header, and every direction record's non-FIR bytes, and stores the FIR taps as exact signed 24-bit byte planes. The build restores the original bytes for the existing parser.

## Source and license

- Dataset: SADIE II Database, D1 / Neumann KU100, University of York Audio Lab
- Record: <https://zenodo.org/records/10886409>
- DOI: <https://doi.org/10.5281/zenodo.10886409>
- Upstream file: <https://sofacoustics.org/data/database/sadie/D1_48K_24bit_256tap_FIR_SOFA.sofa>
- License: Apache-2.0. Retain the University of York / SADIE II attribution.
- OpenJOC asset: `sadie-ii-d1-ku100.ojhrtf`, 18,374,724 bytes
- SHA-256: `78d048a68f84d34051578c262e401e35baa0e718901f85349afe0232f985d4df`

OpenJOC's preparation converts the HDF5 SOFA file to its `.ojhrtf` v2 record table and keeps 15 exact virtual-speaker aliases. It does not EQ, resample, or quantize the measurements. This package adds only the lossless transport encoding above.

Install the decoder with `cargo install openjoc-cli --locked`. Add the library with `cargo add openjoc-api`.
