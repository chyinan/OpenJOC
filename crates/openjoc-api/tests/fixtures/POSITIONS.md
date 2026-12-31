# Position-observer compatibility fixture

`positions-v1.ec3` is a three-AU, 12,288-byte synthetic E-AC-3 JOC
stream derived solely from the repository's generated `joc.lifecycle.ec3`
fixture. `c_abi_position_fixture_is_reproducible` in
`cross_au_updates.rs` constructs the same stream, modifies only bounded
OAMD/complexity/sequence syntax, and restores the E-AC-3 CRC. No external
soundtrack, user media, or proprietary recording is included.

The two-slot OAMD prefix is independent LFE then one dynamic object.
At AU 0 it announces a position at source sample 0 and another ramped
position at sample 1,920 (512-sample ramp). AU 1 has no new object
metadata. AU 2 is a sequence-zero splice with an inactive update at
sample 3,072. It deliberately separates source announcement from
effective timing and tests a new topology epoch without changing slot
identity. The native C consumer uses this fixture for both direct and
fragmented-stream decode.

SHA-256: `45726ca61170813ab24d0ce43a92fbc7a86d517697a5f6604fcb11ebd7e63953`.
