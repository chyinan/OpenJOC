#include "openjoc.h"

#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

enum { AU_BYTES = 4096, FIXTURE_BYTES = 3 * AU_BYTES };
typedef struct {
    openjoc_decoder *direct;
    openjoc_stream_decoder *stream;
} decoder_handle;

static decoder_handle create(int stream) {
    openjoc_decoder_config config;
    decoder_handle handle = {0};
    assert(openjoc_decoder_config_init_v1_7(&config) == OPENJOC_STATUS_OK);
    config.speaker_layout = "7.1.4";
    if (stream) {
        assert(openjoc_stream_decoder_create(&config, &handle.stream) == OPENJOC_STATUS_OK);
    } else {
        assert(openjoc_decoder_create(&config, &handle.direct) == OPENJOC_STATUS_OK);
    }
    return handle;
}

static void destroy(decoder_handle h) {
    if (h.stream) openjoc_stream_decoder_destroy(h.stream);
    else openjoc_decoder_destroy(h.direct);
}

static openjoc_status enable(decoder_handle h) {
    return h.stream ? openjoc_stream_decoder_enable_object_positions(h.stream)
                    : openjoc_decoder_enable_object_positions(h.direct);
}

static openjoc_status read_batch_sizes(decoder_handle h,
        openjoc_object_positions_batch_v1 *batch, size_t batch_size,
        openjoc_object_position_v1 *rows, size_t row_size, size_t capacity) {
    return h.stream
        ? openjoc_stream_decoder_read_object_positions_v1(h.stream, batch, batch_size, rows, row_size, capacity)
        : openjoc_decoder_read_object_positions_v1(h.direct, batch, batch_size, rows, row_size, capacity);
}

static openjoc_status read_batch(decoder_handle h,
        openjoc_object_positions_batch_v1 *batch,
        openjoc_object_position_v1 *rows, size_t capacity) {
    return read_batch_sizes(h, batch, sizeof(*batch), rows, sizeof(*rows), capacity);
}

static openjoc_status send_packet(decoder_handle h, const uint8_t *p, size_t n, int64_t pts) {
    return h.stream ? openjoc_stream_decoder_send_chunk(h.stream, p, n, pts, 0)
                    : openjoc_decoder_send_packet(h.direct, p, n, pts, 0);
}

static openjoc_status receive(decoder_handle h, openjoc_pcm_frame *frame) {
    return h.stream ? openjoc_stream_decoder_receive_frame(h.stream, frame)
                    : openjoc_decoder_receive_frame(h.direct, frame);
}

static openjoc_status drain(decoder_handle h) {
    return h.stream ? openjoc_stream_decoder_drain(h.stream)
                    : openjoc_decoder_drain(h.direct);
}

static openjoc_status reset(decoder_handle h) {
    return h.stream ? openjoc_stream_decoder_reset(h.stream)
                    : openjoc_decoder_reset(h.direct);
}

static void assert_audio_status(openjoc_status s) {
    assert(s == OPENJOC_STATUS_OK || s == OPENJOC_STATUS_FRAME_AVAILABLE ||
           s == OPENJOC_STATUS_NEED_MORE_INPUT || s == OPENJOC_STATUS_END_OF_STREAM);
}

/* Compare the PCM and frame metadata immediately, before either next receive. */
static void pump_pair(decoder_handle off, decoder_handle on, size_t *samples) {
    for (;;) {
        openjoc_pcm_frame a, b;
        assert(openjoc_pcm_frame_init(&a) == OPENJOC_STATUS_OK);
        assert(openjoc_pcm_frame_init(&b) == OPENJOC_STATUS_OK);
        openjoc_status sa = receive(off, &a), sb = receive(on, &b);
        assert(sa == sb);
        assert_audio_status(sa);
        if (sa != OPENJOC_STATUS_FRAME_AVAILABLE) return;
        assert(a.sample_count == b.sample_count && a.sample_rate == b.sample_rate);
        assert(a.sample_format == b.sample_format && a.pts_samples == b.pts_samples);
        assert(a.channel_count == b.channel_count && a.data_len == b.data_len);
        assert(strcmp(a.layout_name, b.layout_name) == 0);
        assert(a.channel_label_count == b.channel_label_count);
        for (size_t ch = 0; ch < a.channel_count; ++ch) {
            const char *la = off.stream ? openjoc_stream_decoder_get_channel_label(off.stream, ch)
                                        : openjoc_decoder_get_channel_label(off.direct, ch);
            const char *lb = on.stream ? openjoc_stream_decoder_get_channel_label(on.stream, ch)
                                      : openjoc_decoder_get_channel_label(on.direct, ch);
            assert(la && lb && strcmp(la, lb) == 0);
        }
        /* A source-position probe must neither consume rows nor invalidate PCM. */
        openjoc_object_positions_batch_v1 batch;
        openjoc_status q = read_batch(on, &batch, NULL, 0);
        assert(q == OPENJOC_STATUS_OK || q == OPENJOC_STATUS_OUTPUT_PENDING);
        assert(a.data && b.data && memcmp(a.data, b.data, a.data_len) == 0);
        *samples += a.sample_count;
    }
}

static void feed_pair(decoder_handle off, decoder_handle on,
                      const uint8_t *packet, int64_t pts, size_t *samples) {
    size_t offset = 0;
    while (offset < AU_BYTES) {
        size_t n = on.stream ? 287 : AU_BYTES;
        if (n > AU_BYTES - offset) n = AU_BYTES - offset;
        int64_t timestamp = offset ? OPENJOC_NO_PTS : pts;
        openjoc_status sa = send_packet(off, packet + offset, n, timestamp);
        openjoc_status sb = send_packet(on, packet + offset, n, timestamp);
        assert(sa == sb);
        if (sa == OPENJOC_STATUS_OUTPUT_PENDING) {
            pump_pair(off, on, samples);
        } else {
            assert_audio_status(sa);
            offset += n;
            pump_pair(off, on, samples);
        }
    }
}

static void assert_canary(const void *data, size_t bytes) {
    const unsigned char *p = data;
    for (size_t i = 0; i < bytes; ++i) assert(p[i] == 0xa5);
}

static void exercise(int stream, int timed, const uint8_t *source) {
    decoder_handle off = create(stream), on = create(stream);
    openjoc_object_positions_batch_v1 batch;
    openjoc_object_position_v1 rows[5];
    assert(read_batch(on, &batch, NULL, 0) == OPENJOC_STATUS_OK);
    assert(!batch.enabled && !batch.pending_count);
    uint64_t initial_epoch = batch.stream_epoch;
    assert(enable(on) == OPENJOC_STATUS_OK);

    size_t samples = 0;
    for (size_t i = 0; i < 3; ++i) {
        int64_t pts = timed && (stream || i > 0)
            ? -1234 + (int64_t)i * 1536 : OPENJOC_NO_PTS;
        feed_pair(off, on, source + i * AU_BYTES, pts, &samples);
    }
    openjoc_status sa = drain(off), sb = drain(on);
    assert(sa == sb);
    assert_audio_status(sa);
    pump_pair(off, on, &samples);
    assert(samples > 3 * 1536);
    assert(read_batch(off, &batch, NULL, 0) == OPENJOC_STATUS_OK);
    assert(!batch.enabled && !batch.pending_count);

    memset(&batch, 0xa5, sizeof(batch));
    memset(rows, 0xa5, sizeof(rows));
    assert(read_batch_sizes(on, &batch, sizeof(batch)-1, rows+1, sizeof(rows[0]), 3)
           == OPENJOC_STATUS_INVALID_ARGUMENT);
    assert(read_batch_sizes(on, &batch, sizeof(batch)+1, rows+1, sizeof(rows[0]), 3)
           == OPENJOC_STATUS_INVALID_ARGUMENT);
    assert(read_batch_sizes(on, &batch, sizeof(batch), rows+1, sizeof(rows[0])-1, 3)
           == OPENJOC_STATUS_INVALID_ARGUMENT);
    assert(read_batch_sizes(on, &batch, sizeof(batch), rows+1, sizeof(rows[0])+1, 3)
           == OPENJOC_STATUS_INVALID_ARGUMENT);
    assert_canary(&batch, sizeof(batch));
    assert_canary(rows, sizeof(rows));
    assert(read_batch(on, &batch, NULL, 0) == OPENJOC_STATUS_OUTPUT_PENDING);
    assert(batch.pending_count == 3);
    assert(enable(on) == OPENJOC_STATUS_OK);
    for (int i = 0; i < 2; ++i) {
        assert(read_batch(on, &batch, rows+1, 2) == OPENJOC_STATUS_OUTPUT_PENDING);
        assert(batch.pending_count == 3);
        assert_canary(rows, sizeof(rows));
    }
    assert(read_batch(on, &batch, rows+1, 3) == OPENJOC_STATUS_OK);
    assert(batch.pending_count == 3 && !batch.dropped_count && !batch.unresolved_aus);
    assert(batch.stream_epoch == initial_epoch && batch.enabled);
    assert(batch.has_coverage_start_sample && batch.coverage_start_sample == 0);
    assert(batch.has_sample_rate && batch.sample_rate == 48000);
    assert(batch.has_source_object_count && batch.source_object_count == 2);
    assert(batch.has_pts_origin == timed);
    if (timed) assert(batch.pts_origin == -1234);
    assert_canary(&rows[0], sizeof(rows[0]));
    assert_canary(&rows[4], sizeof(rows[4]));
    for (size_t i = 1; i <= 3; ++i) {
        assert(rows[i].object_index == 1 && rows[i].source_object_count == 2);
    }
    assert(rows[1].announcement_sample == 0 && rows[1].start_sample == 0);
    assert(rows[2].announcement_sample == 0 && rows[2].start_sample == 1920);
    assert(rows[2].ramp_samples == 512);
    assert(rows[1].x == 0.0 && rows[1].y == 0.0 && rows[1].z == 1.0);
    assert(rows[2].x == 1.0 && rows[2].y == 0.0 && rows[2].z == 1.0);
    assert(rows[1].flags & OPENJOC_OBJECT_POSITION_HAS_POSITION);
    assert(rows[2].flags & OPENJOC_OBJECT_POSITION_HAS_POSITION);
    /* Earlier direct announcements remain untimed when a later AU anchors PTS. */
    assert(!!(rows[1].flags & OPENJOC_OBJECT_POSITION_HAS_ANNOUNCEMENT_PTS) == (timed && stream));
    assert(!!(rows[2].flags & OPENJOC_OBJECT_POSITION_HAS_ANNOUNCEMENT_PTS) == (timed && stream));
    assert(rows[3].announcement_sample == 3072 && rows[3].start_sample == 3072);
    assert(rows[3].topology_epoch == rows[2].topology_epoch + 1);
    assert(!!(rows[3].flags & OPENJOC_OBJECT_POSITION_HAS_ANNOUNCEMENT_PTS) == timed);
    assert(!(rows[3].flags & OPENJOC_OBJECT_POSITION_HAS_POSITION));
    assert(!rows[3].active && rows[3].x == 0.0 && rows[3].y == 0.0 && rows[3].z == 0.0);
    assert(read_batch(on, &batch, rows+1, 3) == OPENJOC_STATUS_OK);
    assert(!batch.pending_count);
    assert(reset(on) == OPENJOC_STATUS_OK && reset(off) == OPENJOC_STATUS_OK);
    assert(read_batch(on, &batch, NULL, 0) == OPENJOC_STATUS_OK);
    assert(batch.enabled && batch.stream_epoch == initial_epoch + 1 && !batch.pending_count);
    destroy(off);
    destroy(on);
}

int main(int argc, char **argv) {
    uint8_t source[FIXTURE_BYTES];
    assert(argc == 2 && openjoc_get_abi_version() >= ((1u << 16) | 8u));
    FILE *file = fopen(argv[1], "rb");
    assert(file != NULL);
    assert(fread(source, 1, sizeof(source), file) == sizeof(source));
    assert(fgetc(file) == EOF);
    fclose(file);
    exercise(0, 1, source);
    exercise(1, 1, source);
    exercise(1, 0, source);
    puts("SOURCE_POSITION_C_ABI_V1=PASS");
    return 0;
}
