/* SPDX-License-Identifier: Apache-2.0 */
#include "worker.h"
#include <stdlib.h>
#include <sys/stat.h>
#ifdef _WIN32
#include <fcntl.h>
#include <io.h>
#define file_stat _stat64
#define descriptor_stat _fstat64
#define file_no _fileno
#define file_seek _fseeki64
#define file_tell _ftelli64
#define is_regular(mode) (((mode) & _S_IFMT) == _S_IFREG)
#else
#include <unistd.h>
#define file_stat stat
#define descriptor_stat fstat
#define file_no fileno
#define file_seek fseeko
#define file_tell ftello
#define is_regular(mode) S_ISREG(mode)
#endif

static int read_bytes(void *opaque, uint8_t *buffer, int length) {
    FILE *file = opaque;
    size_t n = fread(buffer, 1, length, file);
    if (n) return (int)n;
    return ferror(file) ? AVERROR(EIO) : AVERROR_EOF;
}

static int write_bytes(void *opaque,
#if LIBAVFORMAT_VERSION_MAJOR >= 61
                       const
#endif
                       uint8_t *buffer, int length) {
    return fwrite(buffer, 1, length, opaque) == (size_t)length ? length : AVERROR(EIO);
}

static int64_t seek_bytes(void *opaque, int64_t offset, int whence) {
    FILE *file = opaque;
    whence &= ~AVSEEK_FORCE;
    if (whence == AVSEEK_SIZE) {
        struct file_stat st;
        return descriptor_stat(file_no(file), &st) == 0 ? st.st_size : AVERROR(EIO);
    }
    if (whence != SEEK_SET && whence != SEEK_CUR && whence != SEEK_END) return AVERROR(EINVAL);
    if (file_seek(file, offset, whence) != 0) return AVERROR(EIO);
    int64_t pos = file_tell(file);
    return pos < 0 ? AVERROR(EIO) : pos;
}

int make_file_io(AVIOContext **io, FILE *file, int output) {
    struct file_stat st;
    if (descriptor_stat(file_no(file), &st) != 0 || !is_regular(st.st_mode) ||
        (output && st.st_size != 0) || file_seek(file, 0, SEEK_SET) != 0)
        return AVERROR(ESPIPE);
    uint8_t *buffer = av_malloc(32768);
    if (!buffer) return AVERROR(ENOMEM);
    *io = avio_alloc_context(buffer, 32768, output, file, output ? NULL : read_bytes,
                             output ? write_bytes : NULL, seek_bytes);
    if (!*io) {
        av_free(buffer);
        return AVERROR(ENOMEM);
    }
    return 0;
}

void free_file_io(AVIOContext **io) {
    if (*io) av_freep(&(*io)->buffer);
    avio_context_free(io);
}

static int positive_arg(const char *arg, int maximum) {
    char *end;
    long n = strtol(arg, &end, 10);
    return *arg >= '0' && *arg <= '9' && !*end && n > 0 && n <= maximum ? (int)n : 0;
}

static int64_t seek_arg(const char *arg) {
    char *end;
    errno = 0;
    unsigned long long value = strtoull(arg, &end, 10);
    return *arg >= '0' && *arg <= '9' && !*end && !errno && value <= INT64_MAX
           ? (int64_t)value : -1;
}

int main(int argc, char **argv) {
    av_log_set_level(AV_LOG_QUIET);
#ifdef _WIN32
    if (_setmode(_fileno(stdin), _O_BINARY) < 0 || _setmode(_fileno(stdout), _O_BINARY) < 0)
        return 1;
#endif
    int result, seeking = 0;
    if (argc == 2 && (!strcmp(argv[1], "probe") || !strcmp(argv[1], "decode"))) {
        result = decode_audio(!strcmp(argv[1], "probe"), 0);
    } else if (argc == 3 && !strcmp(argv[1], "decode-from")) {
        int64_t frame = seek_arg(argv[2]);
        seeking = 1;
        result = frame >= 0 ? decode_audio(0, frame) : AVERROR(EINVAL);
    } else if (argc == 4 && !strcmp(argv[1], "encode-m4a")) {
        int rate = positive_arg(argv[2], 768000);
        int channels = positive_arg(argv[3], 8);
        result = rate && channels ? encode_m4a(rate, channels) : AVERROR(EINVAL);
    } else {
        fputs("Expected probe, decode, decode-from FRAME, or encode-m4a RATE CHANNELS.\n", stderr);
        return 2;
    }
    if (result >= 0 && fflush(stdout) != 0) result = AVERROR(EIO);
    if (result >= 0) return 0;
    if (seeking && result == AVERROR(ENOSYS)) {
        fputs("This audio requires sequential seeking.\n", stderr);
        return 4;
    }
    if (result == AVERROR_STREAM_NOT_FOUND) {
        fputs("No supported audio track.\n", stderr);
        return 3;
    } else {
        char message[AV_ERROR_MAX_STRING_SIZE];
        av_strerror(result, message, sizeof(message));
        fprintf(stderr, "Audio processing failed: %s.\n", message);
    }
    return 1;
}
