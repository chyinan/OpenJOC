# JOC rendering

The canonical speaker and binaural rendering guide is maintained in the [OpenJOC documentation site](site/using/speaker-rendering.md).

This repository path is retained as a short compatibility pointer for existing links.

### File sample encoding

`decode`, `decode-payload`, and `render-joc` accept `--output-format f32|f64`.
The default remains `f32`; `--reference-f64` is retained as an alias for
`--output-format f64`. Repeating the same selection is allowed; conflicting
selections are rejected regardless of order. This selects file encoding only,
not another renderer or a higher-precision decoding path. In particular, the
normal `OpenJocSession` render path supplies f32 PCM, which is widened when
writing an f64 file; widening does not restore precision. The output path's
extension still selects WAV or CAF where supported.

Performance report schema v1 retains the `output_conversion_wav_write` key
for compatibility. Its duration covers output conversion and file writing for
both WAV and CAF.


### Legacy standard-bed splice with zero reconstruction

In automatic streaming playback, a sequence-zero splice can enter a
V1.1.1 standard speaker bed carried with a 5.X + Phase JOC programme. If
every explicitly transmitted, interpolated full-band matrix is exactly zero,
the decoder checks both the direct and quadrature PCM for exact zero after
the fresh/reset synthesis bank. All non-LFE essences are then zero regardless of their ordering
(TS 103 420 §6.6.6). This case needs no guessed row-to-speaker mapping.
The preceding interval drains normally, including its QMF history. The
independent, active unity-gain LFE is retained once (§6.3.2.2); normal stereo
fold-down and output gain still apply. The compatibility full-band downmix
is not added to the object presentation.

This is not a general decoder for legacy speaker beds with nonzero matrices.
It does not infer object identities or delete quiet content based on a PCM
threshold. Speaker playback and binaural playback share the streaming speaker stage;
binaural processing retains its own filter history and drain. Forced object
binding and full captured-scene validation retain
their existing restrictions.
