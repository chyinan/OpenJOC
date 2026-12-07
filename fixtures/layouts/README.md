# Side-first speaker layouts

These layout files use the channel order the ecosystem writes:
the side pair before the rear pair. OpenJOC's `--layout` presets keep the
standard `WAVEFORMATEXTENSIBLE` order (`FL, FR, FC, LFE, Lb, Rb, Ls, Rs`),
because that is the only bed order the standard speaker mask (`0x63F`) can
express. Custom layouts carry no mask, so the side-first order is expressible
through `--layout-file`.

| File | Channels | Order |
| --- | --- | --- |
| `7.1-side-first.json` | 8 | FL, FR, FC, LFE, Ls, Rs, Lb, Rb |
| `7.1.2-side-first.json` | 10 | … + TFL, TFR |
| `7.1.4-side-first.json` | 12 | … + TFL, TFR, TBL, TBR |
| `7.1.6-side-first.json` | 14 | … + Ltf, Rtf, Ltm, Rtm, Ltr, Rtr |
| `9.1-side-first.json` | 10 | bed + Lw, Rw |
| `9.1.4-side-first.json` | 14 | bed + Lw, Rw, TFL, TFR, TBL, TBR |

Use these when comparing a render against the conformance fixtures or DEE output, or whenever a
byte-exact bed comparison is required:

```
openjoc render-joc stream.ec3 --layout-file fixtures/layouts/7.1-side-first.json \
    --output render.wav --drc disabled --no-progress
```

## Behaviour

The Flat7 point presentation maps its channels by speaker identity, so both
the standard and the side-first bed order receive the correct side and rear rows;
only the slot order in the written file differs. Wide and upper-layer speakers
are written exactly silent, which is what the conformance fixture set produces for
the observed legacy carrier streams.

Layouts that drop bed speakers (2.0, 5.1, 5.1.2, 5.1.4) are not matched by the point presentation: the
conformance fixture set re-renders a reduced bed instead of dropping channels, and
OpenJOC still routes those layouts through the general bridge.

Custom layouts need one full-range speaker plus a distinct geometry per
speaker; keep the LFE role on the LFE entry so it stays outside the spatial
panner.
