// SPDX-License-Identifier: Apache-2.0
#include "nemotron3_diar.h"

#include <array>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cwchar>
#include <memory>
#include <vector>

#ifdef _WIN32
#include <fcntl.h>
#include <io.h>
#include <windows.h>
#endif

// These exist only in the build-local adaptation of CrispASR's source.
void utterlane_speaker_profile(nemotron3_diar_context*);
bool utterlane_speaker_failed(const nemotron3_diar_stream*);
unsigned utterlane_speaker_forwards(const nemotron3_diar_context*);

namespace {
constexpr unsigned max_samples = 192000;
constexpr int channels = 8;
constexpr int max_rows = 1400;
const std::array<unsigned char, 8> protocol{'U', 'L', 'S', 'P', 1, 0, 0, 0};

int serve(const char* path, int batch) {
    auto params = nemotron3_diar_default_params();
    params.n_threads = 4;
    params.use_gpu = false;
    params.verbosity = 0;
    std::unique_ptr<nemotron3_diar_context, decltype(&nemotron3_diar_free)> model(
        nemotron3_diar_init_from_file(path, params), nemotron3_diar_free);
    if (!model || nemotron3_diar_n_speakers(model.get()) != channels) return 1;
    utterlane_speaker_profile(model.get());
    std::unique_ptr<nemotron3_diar_stream, decltype(&nemotron3_diar_stream_free)> stream(
        nemotron3_diar_stream_begin(model.get(), "low_latency"), nemotron3_diar_stream_free);
    if (!stream) return 1;
    // This caps only the number of already-complete steps in a forward. A single ready step runs immediately.
    nemotron3_diar_stream_set_catchup(stream.get(), batch);
    if (std::fwrite(protocol.data(), 1, protocol.size(), stdout) != protocol.size() || std::fflush(stdout)) return 1;

    std::vector<std::int16_t> pcm;
    std::vector<float> input;
    for (;;) {
        std::uint32_t count = 0;
        if (std::fread(&count, 1, sizeof(count), stdin) != sizeof(count) || count > max_samples) return 1;
        pcm.resize(count);
        input.resize(count);
        if (count && std::fread(pcm.data(), sizeof(pcm[0]), count, stdin) != count) return 1;
        for (std::size_t i = 0; i < count; ++i) input[i] = pcm[i] / 32768.0f;
        int rows = 0;
        const auto before = utterlane_speaker_forwards(model.get());
        std::unique_ptr<float, decltype(&std::free)> output(
            count ? nemotron3_diar_stream_push(stream.get(), input.data(), count, &rows)
                  : nemotron3_diar_stream_end(stream.get(), &rows), std::free);
        const auto after = utterlane_speaker_forwards(model.get());
        const bool ok = !utterlane_speaker_failed(stream.get()) && rows >= 0 && rows <= max_rows && (!rows || output);
        const std::uint32_t header[] = {ok ? 0u : 1u, ok ? static_cast<std::uint32_t>(rows) : 0u, after - before};
        const auto values = ok ? static_cast<std::size_t>(rows) * channels : 0;
        if (std::fwrite(header, sizeof(header[0]), 3, stdout) != 3 ||
            (values && std::fwrite(output.get(), sizeof(float), values, stdout) != values) || std::fflush(stdout)) return 1;
        if (!ok) return 1;
        if (!count) return 0;
    }
}
}  // namespace

#ifdef _WIN32
int wmain(int argc, wchar_t** argv) {
    if (argc != 3 || _setmode(_fileno(stdin), _O_BINARY) < 0 || _setmode(_fileno(stdout), _O_BINARY) < 0) return 1;
    const int size = WideCharToMultiByte(CP_UTF8, WC_ERR_INVALID_CHARS, argv[1], -1, nullptr, 0, nullptr, nullptr);
    if (size <= 0) return 1;
    std::vector<char> path(size);
    if (!WideCharToMultiByte(CP_UTF8, WC_ERR_INVALID_CHARS, argv[1], -1, path.data(), size, nullptr, nullptr)) return 1;
    wchar_t* end = nullptr;
    const long batch = std::wcstol(argv[2], &end, 10);
    if (*end || batch < 1 || batch > 16) return 1;
    return serve(path.data(), static_cast<int>(batch));
}
#else
int main(int argc, char** argv) {
    if (argc != 3) return 1;
    char* end = nullptr;
    const long batch = std::strtol(argv[2], &end, 10);
    if (*end || batch < 1 || batch > 16) return 1;
    return serve(argv[1], static_cast<int>(batch));
}
#endif
