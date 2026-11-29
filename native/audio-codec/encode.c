/* SPDX-License-Identifier: Apache-2.0 */
#include "worker.h"
#include <libavutil/mathematics.h>

typedef struct {
    AVFormatContext *mux;
    AVCodecContext *codec;
    AVStream *stream;
    AVPacket *packet;
    AVFrame *frame;
    SwrContext *swr;
    int filled;
    int64_t next_pts;
} Encoder;

/* Preserve ordinary AAC sampling rates. Convert other capture clocks instead of relabeling the samples. */
static int aac_rate(int input) {
    const int rates[] = {96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350};
    for (unsigned i = 0; i < sizeof(rates) / sizeof(*rates); ++i)
        if (rates[i] == input) return input;
    return 48000;
}

static int write_packets(Encoder *e, AVFrame *frame) {
    int err = avcodec_send_frame(e->codec, frame);
    if (err < 0) return err;
    while ((err = avcodec_receive_packet(e->codec, e->packet)) >= 0) {
        av_packet_rescale_ts(e->packet, e->codec->time_base, e->stream->time_base);
        e->packet->stream_index = e->stream->index;
        err = av_write_frame(e->mux, e->packet);
        av_packet_unref(e->packet);
        if (err < 0) return err;
    }
    return err == AVERROR_EOF || (frame && err == AVERROR(EAGAIN)) ? 0 : err;
}

static int send_filled(Encoder *e) {
    e->frame->pts = e->next_pts;
    e->frame->nb_samples = e->filled;
    e->next_pts += e->filled;
    e->filled = 0;
    return write_packets(e, e->frame);
}

static int convert_input(Encoder *e, const uint8_t **input, int samples) {
    int capacity = e->codec->frame_size;
    for (;;) {
        if (!e->filled) {
            e->frame->nb_samples = capacity;
            int err = av_frame_make_writable(e->frame);
            if (err < 0) return err;
        }
        uint8_t *planes[8]; /* The command accepts at most 8 channels; the AAC encoder consumes FLTP. */
        for (int c = 0; c < e->codec->ch_layout.nb_channels; ++c)
            planes[c] = e->frame->extended_data[c] + (size_t)e->filled * sizeof(float);
        int n = swr_convert(e->swr, planes, capacity - e->filled, input, samples);
        if (n < 0) return n;
        e->filled += n;
        if (e->filled < capacity) {
            if (!input && n) continue; /* Flush until swresample explicitly reports zero remaining samples. */
            return 0;
        }
        int err = send_filled(e);
        if (err < 0) return err;
        samples = 0;
    }
}

static int read_pcm(Encoder *e, int input_rate, int channels) {
    int16_t buffer[1024 * 8];
    /* Keep the rate-conversion backlog about one AAC frame even at unusual input rates. */
    int chunk = (int)av_rescale_rnd(1024, input_rate, e->codec->sample_rate, AV_ROUND_UP);
    if (chunk > 1024) chunk = 1024;
    size_t stride = (size_t)channels * 2, capacity = chunk * stride;
    int err;
    for (;;) {
        size_t n = fread(buffer, 1, capacity, stdin);
        if (ferror(stdin)) return AVERROR(EIO);
        if (n % stride) return AVERROR_INVALIDDATA;
        if (!n) break;
        swap_pcm16_if_needed((uint8_t *)buffer, n);
        const uint8_t *input[] = {(uint8_t *)buffer};
        if ((err = convert_input(e, input, (int)(n / stride))) < 0) return err;
    }
    if ((err = convert_input(e, NULL, 0)) < 0) return err;
    if (e->filled && (err = send_filled(e)) < 0) return err;
    if (!e->next_pts) return AVERROR_INVALIDDATA;
    return write_packets(e, NULL);
}

int encode_m4a(int rate, int channels) {
    Encoder e = {0};
    AVIOContext *io = NULL;
    AVDictionary *options = NULL;
    const AVCodec *aac = avcodec_find_encoder_by_name("aac");
    if (!aac) return AVERROR_ENCODER_NOT_FOUND;
    int err = make_file_io(&io, stdout, 1);
    if (err < 0) goto done;
    if ((err = avformat_alloc_output_context2(&e.mux, NULL, "ipod", NULL)) < 0) goto done;
    e.mux->pb = io;
    e.mux->flags |= AVFMT_FLAG_CUSTOM_IO;
    e.stream = avformat_new_stream(e.mux, NULL);
    e.codec = avcodec_alloc_context3(aac);
    e.frame = av_frame_alloc();
    e.packet = av_packet_alloc();
    if (!e.stream || !e.codec || !e.frame || !e.packet) { err = AVERROR(ENOMEM); goto done; }
    e.codec->sample_fmt = AV_SAMPLE_FMT_FLTP;
    e.codec->sample_rate = aac_rate(rate);
    e.codec->time_base = (AVRational){1, e.codec->sample_rate};
    e.codec->bit_rate = 96000;
#ifdef AV_PROFILE_AAC_LOW
    e.codec->profile = AV_PROFILE_AAC_LOW;
#else
    e.codec->profile = FF_PROFILE_AAC_LOW;
#endif
    av_channel_layout_default(&e.codec->ch_layout, channels);
    if (e.mux->oformat->flags & AVFMT_GLOBALHEADER) e.codec->flags |= AV_CODEC_FLAG_GLOBAL_HEADER;
    if ((err = avcodec_open2(e.codec, aac, NULL)) < 0) goto done;
    if ((err = avcodec_parameters_from_context(e.stream->codecpar, e.codec)) < 0) goto done;
    e.stream->time_base = e.codec->time_base;
    e.frame->nb_samples = e.codec->frame_size;
    e.frame->format = e.codec->sample_fmt;
    e.frame->sample_rate = e.codec->sample_rate;
    if ((err = av_channel_layout_copy(&e.frame->ch_layout, &e.codec->ch_layout)) < 0 ||
        (err = av_frame_get_buffer(e.frame, 0)) < 0) goto done;
    err = swr_alloc_set_opts2(&e.swr, &e.codec->ch_layout, e.codec->sample_fmt, e.codec->sample_rate,
                              &e.codec->ch_layout, AV_SAMPLE_FMT_S16, rate, 0, NULL);
    if (err < 0 || (err = swr_init(e.swr)) < 0) goto done;
    /* Fragment the sample table; delay the first moov so the edit list can carry encoder priming. */
    if ((err = av_dict_set(&options, "movflags", "+delay_moov+default_base_moof+skip_trailer", 0)) < 0 ||
        (err = av_dict_set(&options, "frag_duration", "2000000", 0)) < 0 ||
        (err = avformat_write_header(e.mux, &options)) < 0) goto done;
    if (av_dict_count(options)) { err = AVERROR_OPTION_NOT_FOUND; goto done; }
    if ((err = read_pcm(&e, rate, channels)) < 0 || (err = av_write_trailer(e.mux)) < 0) goto done;
    avio_flush(io);
    err = io->error;
done:
    av_dict_free(&options);
    swr_free(&e.swr);
    av_frame_free(&e.frame);
    av_packet_free(&e.packet);
    avcodec_free_context(&e.codec);
    avformat_free_context(e.mux);
    free_file_io(&io);
    return err;
}
