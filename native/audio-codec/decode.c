/* SPDX-License-Identifier: Apache-2.0 */
#include "worker.h"
#include <libavutil/intreadwrite.h>
#include <libavutil/mathematics.h>

#define PCM_RATE 16000
#define SEEK_PREROLL (2 * PCM_RATE)

typedef struct {
    AVCodecContext *codec;
    AVFrame *frame;
    SwrContext *swr;
    AVChannelLayout layout;
    int rate;
    enum AVSampleFormat format;
    int heard_frame;
    int probe;
    AVRational time_base;
    int64_t first_pts;
    int64_t seek_frame;
    int64_t discard;
    int seek_pending;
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
        int skip = d->discard < n ? (int)d->discard : n;
        d->discard -= skip;
        size_t bytes = (size_t)(n - skip) * 2;
        swap_pcm16_if_needed((uint8_t *)(pcm + skip), bytes);
        if (fwrite(pcm + skip, 1, bytes, stdout) != bytes) return AVERROR(EIO);
        if (!n || (input && n < 4096)) return 0;
        count = 0;
    }
}

static int seek_trim(Decoder *d, const AVFrame *f) {
    int64_t pts = f->best_effort_timestamp;
    if (pts == AV_NOPTS_VALUE || pts < d->first_pts || f->sample_rate <= 0 ||
        (d->first_pts < 0 && pts > INT64_MAX + d->first_pts))
        return AVERROR(ENOSYS);
    AVRational input_clock = {1, f->sample_rate};
    int64_t position = av_rescale_q(pts - d->first_pts, d->time_base, input_clock);
    if (position < 0) return AVERROR(ENOSYS);
    /* Restart resampling at an input sample that lies exactly on the PCM16k grid. The preroll warms up the codec and resampling filters before emitting. */
    int phase = f->sample_rate / (int)av_gcd(f->sample_rate, PCM_RATE);
    int trim = (int)((phase - position % phase) % phase);
    if (trim >= f->nb_samples) return f->nb_samples;
    if (position > INT64_MAX - trim) return AVERROR(ENOSYS);
    int64_t base = av_rescale_q(position + trim, input_clock, (AVRational){1, PCM_RATE});
    if (base < 0 || base > d->seek_frame - PCM_RATE / 10) return AVERROR(ENOSYS);
    d->discard = d->seek_frame - base;
    d->seek_pending = 0;
    return trim;
}

static int consume_frame(Decoder *d) {
    AVFrame *f = d->frame;
    if ((f->flags & AV_FRAME_FLAG_CORRUPT) || f->decode_error_flags || f->nb_samples <= 0)
        return AVERROR_INVALIDDATA;
    d->heard_frame = 1;
    if (d->probe) {
        d->first_pts = f->best_effort_timestamp;
        return 0;
    }
    int trim = 0;
    if (d->seek_pending) {
        trim = seek_trim(d, f);
        if (trim < 0) return trim;
        if (trim == f->nb_samples) return 0;
    }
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
        err = swr_alloc_set_opts2(&d->swr, &mono, AV_SAMPLE_FMT_S16, PCM_RATE, &d->layout, d->format, d->rate, 0, NULL);
        if (err < 0 || (err = swr_init(d->swr)) < 0) return err;
    }
    if (trim) {
        const uint8_t *planes[8];
        int planar = av_sample_fmt_is_planar(d->format);
        int channels = f->ch_layout.nb_channels;
        if (channels < 1 || channels > 8) return AVERROR(ENOSYS);
        int stride = av_get_bytes_per_sample(d->format) * (planar ? 1 : channels);
        for (int c = 0; c < (planar ? channels : 1); ++c)
            planes[c] = f->extended_data[c] + (size_t)trim * stride;
        return emit_pcm(d, planes, f->nb_samples - trim);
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

static int seek_aac(AVFormatContext *format, AVPacket *packet, Decoder *d, int track, int64_t frame) {
    const AVDictionaryEntry *brand = av_dict_get(format->metadata, "major_brand", NULL, 0);
    if (frame <= SEEK_PREROLL || !brand || strcmp(brand->value, "M4A ") ||
        strncmp(format->iformat->name, "mov,", 4) || d->codec->codec_id != AV_CODEC_ID_AAC ||
        d->codec->ch_layout.nb_channels < 1 || d->codec->ch_layout.nb_channels > 8)
        return AVERROR(ENOSYS);
    d->probe = 1;
    int err;
    while ((err = av_read_frame(format, packet)) >= 0) {
        if (packet->stream_index == track)
            err = packet->flags & AV_PKT_FLAG_CORRUPT ? AVERROR_INVALIDDATA : decode_packet(d, packet);
        av_packet_unref(packet);
        if (err < 0) return err;
        if (d->heard_frame) break;
    }
    if (!d->heard_frame || d->first_pts == AV_NOPTS_VALUE) return AVERROR(ENOSYS);
    d->time_base = format->streams[track]->time_base;
    int64_t preroll = av_rescale_q(frame - SEEK_PREROLL, (AVRational){1, PCM_RATE}, d->time_base);
    if (preroll < 0 || (d->first_pts > 0 && preroll > INT64_MAX - d->first_pts) ||
        av_seek_frame(format, track, d->first_pts + preroll, AVSEEK_FLAG_BACKWARD) < 0)
        return AVERROR(ENOSYS);
    avcodec_flush_buffers(d->codec);
    d->probe = 0;
    d->heard_frame = 0;
    d->seek_frame = frame;
    d->seek_pending = 1;
    return 0;
}

int decode_audio(int probe_only, int64_t seek_frame) {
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
    if (seek_frame && (err = seek_aac(format, packet, &decoder, track, seek_frame)) < 0)
        goto done;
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
    if (err >= 0 && seek_frame && (decoder.seek_pending || decoder.discard))
        err = AVERROR(ENOSYS);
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
