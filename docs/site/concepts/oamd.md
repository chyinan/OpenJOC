# OAMD

OAMD is the object audio metadata carried alongside the JOC reconstruction data. OpenJOC decodes the supported metadata prefix and timeline into a renderer-independent scene representation.

In the supported E-AC-3 JOC path, OAMD arrives as a payload inside in-band EMDF. OpenJOC extracts that payload from the carrier and decodes the supported metadata prefix and timeline into renderer-independent spatial metadata. The separate JOC payload drives reconstruction of carrier-local object signals; OAMD itself is metadata, not object PCM. The JOC-signal-to-OAMD association is admitted only under the profiles listed in the [capability matrix](../project/capabilities.md).

## Profiles

- `ETSI_STRICT` follows the published ETSI constraints and rejects reserved syntax.
- `OBSERVED_VENDOR_COMPAT` is a partial, explicit compatibility policy. It preserves opaque continuation and records deviations without assigning vendor semantics.
- `AUTO` selects the appropriate supported policy for the command context; it never silently turns strict rejection into compatibility acceptance.

The observed raw OAMD `warp=3` value is represented as `ReservedWarpMode` under strict validation. One exact raw3-compatible decoded-object profile is admitted for the scoped carrier-local binding path; that does not resolve the raw3 semantic meaning for the general bridge.

## Position timeline

OpenJOC retains decoded position events in the sample domain. Multiple updates remain distinct, and a discontinuity resets timing state rather than applying stale metadata to the next segment.

For 48 kHz, 1,536-sample access units with a stable topology, an object update can be announced in one AU but take effect in the next (ETSI TS 103 420 §§5.5.6–5.5.7). For example, AU 0 + 1,920 and AU 1 + 384 address the same source sample. Scene capture keeps the exact sample and ramp; the generic speaker bridge uses its existing 32-sample control grid. Updates tied on that grid retain payload order. Ending the programme or changing metadata epoch before an outstanding update can be applied is an error, not an instruction to apply it early or to the next programme. An explicit session reset discards pending state.

This support concerns the object element’s timing relative to the payload base already supplied by the decoder. It does not add EMDF transport-offset scheduling, support for other frame sizes/rates, or cross-AU scheduling for the separate legacy Flat7 point renderer.

For reconstructed ADM export, supported finite OAMD room coordinates are converted once at the ADM boundary. The exporter does not reuse the OAMD coordinate convention as if it were ADM Cartesian space.

## Unsupported metadata

Gain, extent, divergence, channel lock, zones, active/inactive transitions, and opaque/additional data are not converted into invented ADM semantics. Depending on policy and profile, unsupported state produces neutral best-effort output with a reason or strict rejection.

See the [capability matrix](../project/capabilities.md) for admission status and [reconstructed ADM semantics](../using/reconstructed-adm-semantics.md) for the export boundary.
