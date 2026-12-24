# PCM24 headroom

JOC reconstruction is performed in floating-point form. A valid reconstructed sample can lie outside the normalized signed-24-bit range before file quantization.

If you want to investigate a standards-compatible storage path, read the
corresponding [open problem and contribution guidance](../project/open-problems.md)
first. The default fail-closed policy is intentional.

```text
valid floating-point reconstruction
        ≠
guaranteed PCM24 representability
```

## Export policy

By default the ADM exporter fails closed when a sample is non-finite or outside the signed 24-bit range. It does not:

- clip or saturate;
- normalize individual objects or tracks;
- apply a hidden limiter;
- silently attenuate the programme.

The adjacent ADM report includes a bounded headroom census with whole-programme and per-signal statistics when export succeeds.

Without an explicit ceiling, the CLI labels a finite out-of-range sample as `openjoc[output-range]` and
reports its track, sample index, and value. This is a PCM24 storage constraint.
Non-finite samples remain decoding failures. A failed export preserves existing
output files and removes its staging files; no success report is published.

This policy protects the meaning of the output. A real-media headroom case is not, by itself, a decoder failure; it means the valid floating reconstruction cannot be represented by the selected integer container without an explicit policy that the exporter intentionally does not invent.

If you need a floating-point speaker or binaural file, use the WAV/CAF render path. If you need reconstructed ADM, treat a range error as an actionable export decision rather than as permission to clip.

To export all object tracks with an explicit common attenuation, use `export-adm --normalize-peak 0`. This measures the programme sample peak and attenuates all rows and Base LFE equally; it never boosts or clips. See [usage and report fields](../using/reconstructed-adm-export.md#production-streaming-and-failure-behavior).
