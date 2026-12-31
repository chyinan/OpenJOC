/* Independent raw-float oracle compiled against the SDK, never Python. */
#include "openjoc.h"
#include <stdio.h>
#include <string.h>
#include <stdlib.h>

static void fail(int s) { fprintf(stderr, "native status %d\n", s); exit(2); }

static int receive(openjoc_stream_decoder *d, FILE *out, FILE *meta) {
    openjoc_pcm_frame f;
    if (openjoc_pcm_frame_init(&f)) fail(-1);
    for (;;) {
        int s = openjoc_stream_decoder_receive_frame(d, &f);
        if (s == OPENJOC_STATUS_NEED_MORE_INPUT || s == OPENJOC_STATUS_END_OF_STREAM) return s;
        if (s != OPENJOC_STATUS_FRAME_AVAILABLE) fail(s);
        if (fwrite(f.data, 1, f.data_len, out) != f.data_len) fail(-2);
        fprintf(meta, "%zu %u %u %lld %s", f.sample_count, f.channel_count,
                f.sample_rate, (long long)f.pts_samples, f.layout_name);
        for (size_t i = 0; i < f.channel_count; ++i)
            fprintf(meta, " %s", openjoc_stream_decoder_get_channel_label(d, i));
        fputc('\n', meta);
    }
}
int main(int argc, char **argv) {
    if (argc != 5) return 1;
    FILE *input = fopen(argv[1], "rb"), *out = fopen(argv[3], "wb"), *meta = fopen(argv[4], "w");
    if (!input || !out || !meta) return 1;
    openjoc_decoder_config cfg;
    if (openjoc_decoder_config_init_v1_7(&cfg)) fail(-3);
    if (!strcmp(argv[2], "stereo")) cfg.render_mode = OPENJOC_RENDER_STEREO;
    else if (!strcmp(argv[2], "D1") || !strcmp(argv[2], "D2")) {
        cfg.render_mode = OPENJOC_RENDER_BINAURAL;
        cfg.hrtf_preset = !strcmp(argv[2], "D2") ? OPENJOC_HRTF_SADIE_D2_KEMAR : OPENJOC_HRTF_SADIE_D1_KU100;
    } else cfg.speaker_layout = argv[2];
    openjoc_stream_decoder *d = NULL;
    int s = openjoc_stream_decoder_create(&cfg, &d);
    if (s) fail(s);
    unsigned char payload[4096];
    size_t n;
    while ((n = fread(payload, 1, sizeof payload, input)) != 0) {
        s = openjoc_stream_decoder_send_chunk(d, payload, n, OPENJOC_NO_PTS, 0);
        if (s != 0 && s != 1 && s != 2) fail(s);
        receive(d, out, meta);
    }
    if (ferror(input)) fail(-4);
    s = openjoc_stream_decoder_drain(d);
    if (s < 0 || s > OPENJOC_STATUS_OUTPUT_PENDING) fail(s);
    if (receive(d, out, meta) != OPENJOC_STATUS_END_OF_STREAM) fail(-5);
    openjoc_stream_decoder_destroy(d);
    fclose(input);
    if (fclose(out) || fclose(meta)) return 2;
    return 0;
}
