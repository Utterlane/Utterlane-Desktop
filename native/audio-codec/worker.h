/* SPDX-License-Identifier: Apache-2.0 */
#pragma once
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <libavcodec/avcodec.h>
#include <libavformat/avformat.h>
#include <libavutil/avconfig.h>
#include <libavutil/channel_layout.h>
#include <libavutil/mem.h>
#include <libswresample/swresample.h>

#if LIBAVUTIL_VERSION_INT < AV_VERSION_INT(57, 28, 100)
#error "FFmpeg 5.1 or later is required (AVChannelLayout)"
#endif

int make_file_io(AVIOContext **io, FILE *file, int output);
void free_file_io(AVIOContext **io);
int decode_audio(int probe_only, int64_t seek_frame);
int encode_m4a(int rate, int channels);

/* FFmpeg's sample formats are native endian; the process interface is always little endian. */
static inline void swap_pcm16_if_needed(uint8_t *data, size_t size) {
#if AV_HAVE_BIGENDIAN
    for (size_t i = 0; i < size; i += 2) {
        uint8_t tmp = data[i];
        data[i] = data[i + 1];
        data[i + 1] = tmp;
    }
#else
    (void)data;
    (void)size;
#endif
}
