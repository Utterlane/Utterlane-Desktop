/* SPDX-License-Identifier: Apache-2.0 */
#include "worker.h"
#include <libavutil/intreadwrite.h>

typedef struct {
    AVCodecContext *codec;
    AVFrame *frame;
    SwrContext *swr;
    AVChannelLayout layout;
    int rate;
    enum AVSampleFormat format;
    int heard_frame;
    int probe;
} Decoder;

static int deny_open(AVFormatContext *format, AVIOContext **io, const char *url,
                     int flags, AVDictionary **options) {
    (void)format; (void)io; (void)url; (void)flags; (void)options;
    return AVERROR(EACCES);
}

/* The Matroska demuxer handles both Matroska and WebM; read the real EBML DocType. */
static int read_vint(const uint8_t *bytes, int end, int *cursor, int keep_marker, uint64_t *value) {
    if (*cursor >= end) return 0;
    int first = bytes[(*cursor)++], mask = 0x80, width = 1;
    while (mask && !(first & mask)) { mask >>= 1; ++width; }
    if (!mask || width - 1 > end - *cursor) return 0;
    *value = keep_marker ? first : first & (mask - 1);
    for (int i = 1; i < width; ++i) *value = (*value << 8) | bytes[(*cursor)++];
    return 1;
}

static int is_webm(const uint8_t *bytes, int length) {
    if (length < 5 || AV_RB32(bytes) != 0x1a45dfa3) return 0;
    int cursor = 4;
    uint64_t size, id;
    if (!read_vint(bytes, length, &cursor, 0, &size)) return 0;
    if (size < (unsigned)(length - cursor)) length = cursor + (int)size;
    while (read_vint(bytes, length, &cursor, 1, &id) &&
           read_vint(bytes, length, &cursor, 0, &size) && size <= (unsigned)(length - cursor)) {
        if (id == 0x4282) return size == 4 && !memcmp(bytes + cursor, "webm", 4);
        cursor += (int)size;
    }
    return 0;
}

static int is_3gp_brand(const char *brand) {
    /* 3GPP also defines extended, streaming, progressive-download and release-specific profiles. */
    return brand[0] == '3' && brand[1] == 'g' && strchr("pegrs", brand[2]) != NULL;
}

static int supported(const AVFormatContext *format, enum AVCodecID id, int webm) {
    const char *name = format->iformat->name;
    if (!strcmp(name, "wav")) {
        switch (id) {
        case AV_CODEC_ID_PCM_U8: case AV_CODEC_ID_PCM_S16LE: case AV_CODEC_ID_PCM_S24LE:
        case AV_CODEC_ID_PCM_S32LE: case AV_CODEC_ID_PCM_S64LE: case AV_CODEC_ID_PCM_F32LE:
        case AV_CODEC_ID_PCM_F64LE: case AV_CODEC_ID_PCM_S16BE: case AV_CODEC_ID_PCM_S24BE:
        case AV_CODEC_ID_PCM_S32BE: case AV_CODEC_ID_PCM_F32BE: case AV_CODEC_ID_PCM_F64BE:
            return 1;
        default: return 0;
        }
    }
    if (!strcmp(name, "mp3")) return id == AV_CODEC_ID_MP3;
    if (!strcmp(name, "aac")) return id == AV_CODEC_ID_AAC;
    if (!strcmp(name, "flac")) return id == AV_CODEC_ID_FLAC;
    if (!strcmp(name, "ogg")) return id == AV_CODEC_ID_VORBIS || id == AV_CODEC_ID_OPUS;
    if (!strcmp(name, "matroska,webm")) return webm && id == AV_CODEC_ID_OPUS;
    if (!strncmp(name, "mov,", 4)) {
        const AVDictionaryEntry *brand = av_dict_get(format->metadata, "major_brand", NULL, 0);
        if (!brand) return 0;
        int three_gp = strlen(brand->value) == 4 && is_3gp_brand(brand->value);
        const AVDictionaryEntry *compat = av_dict_get(format->metadata, "compatible_brands", NULL, 0);
        if (compat) {
            size_t length = strlen(compat->value);
            for (size_t i = 0; !three_gp && i + 4 <= length; i += 4)
                three_gp = is_3gp_brand(compat->value + i);
        }
        if (three_gp)
            return id == AV_CODEC_ID_AMR_NB || id == AV_CODEC_ID_AMR_WB || id == AV_CODEC_ID_AAC;
        return id == AV_CODEC_ID_AAC && (!strcmp(brand->value, "M4A ") ||
               !strncmp(brand->value, "iso", 3) || !strcmp(brand->value, "mp41") || !strcmp(brand->value, "mp42"));
    }
    return 0;
}

/* Pass a non-null plane array for ordinary draining: NULL tells swresample to flush its filter tail. */
static int emit_pcm(Decoder *d, const uint8_t **input, int count) {
    int16_t pcm[4096];
    uint8_t *plane[] = {(uint8_t *)pcm};
    for (;;) {
        int n = swr_convert(d->swr, plane, 4096, input, count);
        if (n < 0) return n;
        size_t bytes = (size_t)n * 2;
        swap_pcm16_if_needed(plane[0], bytes);
        if (fwrite(pcm, 1, bytes, stdout) != bytes) return AVERROR(EIO);
        if (!n || (input && n < 4096)) return 0;
        count = 0;
    }
}

static int consume_frame(Decoder *d) {
    AVFrame *f = d->frame;
    if ((f->flags & AV_FRAME_FLAG_CORRUPT) || f->decode_error_flags || f->nb_samples <= 0)
        return AVERROR_INVALIDDATA;
    d->heard_frame = 1;
    if (d->probe) return 0;
    int err;
    if (!d->swr || d->rate != f->sample_rate || d->format != f->format ||
        av_channel_layout_compare(&d->layout, &f->ch_layout)) {
        if (d->swr && (err = emit_pcm(d, NULL, 0)) < 0) return err;
        swr_free(&d->swr);
        av_channel_layout_uninit(&d->layout);
        if ((err = av_channel_layout_copy(&d->layout, &f->ch_layout)) < 0) return err;
        d->rate = f->sample_rate;
        d->format = (enum AVSampleFormat)f->format;
        AVChannelLayout mono = AV_CHANNEL_LAYOUT_MONO;
        err = swr_alloc_set_opts2(&d->swr, &mono, AV_SAMPLE_FMT_S16, 16000, &d->layout, d->format, d->rate, 0, NULL);
        if (err < 0 || (err = swr_init(d->swr)) < 0) return err;
    }
    return emit_pcm(d, (const uint8_t **)f->extended_data, f->nb_samples);
}

static int decode_packet(Decoder *d, const AVPacket *packet) {
    int err = avcodec_send_packet(d->codec, packet);
    if (err < 0) return err;
    while ((err = avcodec_receive_frame(d->codec, d->frame)) >= 0) {
        err = consume_frame(d);
        av_frame_unref(d->frame);
        if (err < 0 || d->probe) return err;
    }
    return err == AVERROR_EOF || (packet && err == AVERROR(EAGAIN)) ? 0 : err;
}

int decode_audio(int probe_only) {
    AVIOContext *io = NULL;
    AVFormatContext *format = avformat_alloc_context();
    AVPacket *packet = av_packet_alloc();
    Decoder decoder = {0};
    decoder.probe = probe_only;
    decoder.frame = av_frame_alloc();
    int err = AVERROR(ENOMEM);
    if (!format || !packet || !decoder.frame) goto done;
    if ((err = make_file_io(&io, stdin, 0)) < 0) goto done;
    uint8_t prefix[4096];
    int prefix_len = avio_read(io, prefix, sizeof(prefix));
    if (prefix_len < 0 || avio_seek(io, 0, SEEK_SET) < 0) { err = AVERROR_INVALIDDATA; goto done; }
    int webm = is_webm(prefix, prefix_len);
    /* RF64 exports carry their real RIFF size in ds64. A decoder may otherwise emit the available tail and report a normal EOF for an incomplete file. */
    if (prefix_len >= 12 && !memcmp(prefix, "RF64", 4) && !memcmp(prefix + 8, "WAVE", 4)) {
        int64_t size = avio_size(io);
        if (prefix_len < 48 || memcmp(prefix + 12, "ds64", 4) || AV_RL32(prefix + 16) < 28 ||
            size < 48 || AV_RL64(prefix + 20) > (uint64_t)(size - 8)) {
            err = AVERROR_INVALIDDATA;
            goto done;
        }
    }
    if (!probe_only && prefix_len >= 12 && !memcmp(prefix, "RIFF", 4) && !memcmp(prefix + 8, "WAVE", 4)) {
        uint32_t declared = AV_RL32(prefix + 4);
        if (declared != UINT32_MAX && avio_size(io) < (int64_t)declared + 8) {
            err = AVERROR_INVALIDDATA;
            goto done;
        }
    }
    format->pb = io;
    format->flags |= AVFMT_FLAG_CUSTOM_IO;
    format->io_open = deny_open;
    format->format_whitelist = av_strdup("wav,mp3,aac,flac,ogg,matroska,webm,mov,mp4,m4a,3gp,3g2,mj2");
    format->protocol_whitelist = av_strdup("none");
    if (!format->format_whitelist || !format->protocol_whitelist) { err = AVERROR(ENOMEM); goto done; }
    if ((err = avformat_open_input(&format, NULL, NULL, NULL)) < 0) goto done;

    /* These demuxers declare audio streams in their headers. Avoid find_stream_info opening video decoders. */
    int track = -1;
    const AVCodec *codec = NULL;
    for (unsigned i = 0; i < format->nb_streams; ++i) {
        AVStream *s = format->streams[i];
        if (s->codecpar->codec_type != AVMEDIA_TYPE_AUDIO || !supported(format, s->codecpar->codec_id, webm))
            continue;
        /* Some native AMR decoders reject SID comfort-noise frames mid-recording. Prefer the FFmpeg OpenCORE wrapper when the packaged build supplies it. */
        const AVCodec *candidate = NULL;
        if (s->codecpar->codec_id == AV_CODEC_ID_AMR_WB)
            candidate = avcodec_find_decoder_by_name("libopencore_amrwb");
        else if (s->codecpar->codec_id == AV_CODEC_ID_AMR_NB)
            candidate = avcodec_find_decoder_by_name("libopencore_amrnb");
        if (!candidate) candidate = avcodec_find_decoder(s->codecpar->codec_id);
        if (candidate && (track == -1 || (s->disposition & AV_DISPOSITION_DEFAULT))) {
            track = (int)i;
            codec = candidate;
            if (s->disposition & AV_DISPOSITION_DEFAULT) break;
        }
    }
    if (!codec) { err = AVERROR_STREAM_NOT_FOUND; goto done; }
    decoder.codec = avcodec_alloc_context3(codec);
    if (!decoder.codec) { err = AVERROR(ENOMEM); goto done; }
    AVStream *stream = format->streams[track];
    if ((err = avcodec_parameters_to_context(decoder.codec, stream->codecpar)) < 0) goto done;
    decoder.codec->pkt_timebase = stream->time_base;
    decoder.codec->err_recognition = AV_EF_CRCCHECK | AV_EF_BITSTREAM | AV_EF_EXPLODE;
    for (unsigned i = 0; i < format->nb_streams; ++i)
        if ((int)i != track) format->streams[i]->discard = AVDISCARD_ALL;
    if ((err = avcodec_open2(decoder.codec, codec, NULL)) < 0) goto done;
    while ((err = av_read_frame(format, packet)) >= 0) {
        if (packet->stream_index == track) {
            err = packet->flags & AV_PKT_FLAG_CORRUPT ? AVERROR_INVALIDDATA : decode_packet(&decoder, packet);
            if (err < 0 || (probe_only && decoder.heard_frame)) goto done;
        }
        av_packet_unref(packet);
    }
    if (err != AVERROR_EOF) goto done;
    if (io->error < 0 && io->error != AVERROR_EOF) { err = io->error; goto done; }
    if ((err = decode_packet(&decoder, NULL)) < 0) goto done;
    if (!decoder.heard_frame) err = AVERROR_INVALIDDATA;
    else if (decoder.swr) err = emit_pcm(&decoder, NULL, 0);
done:
    av_channel_layout_uninit(&decoder.layout);
    swr_free(&decoder.swr);
    av_frame_free(&decoder.frame);
    avcodec_free_context(&decoder.codec);
    av_packet_free(&packet);
    avformat_close_input(&format);
    free_file_io(&io);
    return err;
}
