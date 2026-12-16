#include "whisper.h"
#include <algorithm>
#include <string>
#include <thread>

extern "C" whisper_context * speech_load(const unsigned char *data, size_t size) {
    auto params = whisper_context_default_params();
    params.use_gpu = false;
    return whisper_init_from_buffer_with_params(const_cast<unsigned char *>(data), size, params);
}

// One warm context, used exclusively by the decoder thread. Copy UTF-8 before
// returning because the next whisper_full call invalidates the segment pointers.
extern "C" int speech_decode(whisper_context *ctx, const float *pcm, int samples,
                             const char *language, char *out, int capacity) {
    auto p = whisper_full_default_params(WHISPER_SAMPLING_GREEDY);
    p.n_threads = std::clamp(std::thread::hardware_concurrency(), 1u, 4u);
    p.language = language;
    p.greedy.best_of = 1;
    p.temperature_inc = 0;
    p.audio_ctx = std::min(1500, std::max(256, samples/320 + 96));
    p.max_tokens = 12 + samples/2000;
    p.no_context = true;
    p.no_timestamps = false;
    p.single_segment = true;
    p.suppress_nst = true;
    p.print_progress = p.print_realtime = p.print_timestamps = false;
    if (whisper_full(ctx, p, pcm, samples) != 0) return -1;
    std::string text;
    for (int i = 0; i < whisper_full_n_segments(ctx); ++i) {
        if (whisper_full_get_segment_no_speech_prob(ctx, i) < 0.6f)
            text += whisper_full_get_segment_text(ctx, i);
    }
    if (text.size() > static_cast<size_t>(capacity)) return -1;
    text.copy(out, text.size());
    return static_cast<int>(text.size());
}

#ifdef _WIN32
#include <windows.h>
#include <mmsystem.h>

// The Windows waveform mapper converts the default endpoint to 16 kHz mono.
// Keep storage stable until all queued buffers have been returned by reset.
struct Mic {
    HWAVEIN handle{};
    WAVEHDR frames[32]{};
    short samples[32][320]{};
    unsigned next{};
    ~Mic() {
        if (!handle) return;
        waveInReset(handle);
        for (auto &frame : frames)
            if (frame.dwFlags & WHDR_PREPARED)
                waveInUnprepareHeader(handle, &frame, sizeof(frame));
        waveInClose(handle);
    }
};

extern "C" Mic * mic_open() {
    auto m = new Mic;
    WAVEFORMATEX fmt{WAVE_FORMAT_PCM, 1, 16000, 32000, 2, 16, 0};
    if (waveInOpen(&m->handle, WAVE_MAPPER, &fmt, 0, 0, CALLBACK_NULL)) {
        delete m;
        return nullptr;
    }
    for (unsigned i = 0; i < 32; ++i) {
        auto &frame = m->frames[i];
        frame.lpData = reinterpret_cast<char *>(m->samples[i]);
        frame.dwBufferLength = sizeof(m->samples[i]);
        if (waveInPrepareHeader(m->handle, &frame, sizeof(frame)) ||
            waveInAddBuffer(m->handle, &frame, sizeof(frame))) {
            delete m;
            return nullptr;
        }
    }
    if (waveInStart(m->handle)) {
        delete m;
        return nullptr;
    }
    return m;
}

extern "C" int mic_read(Mic *m, float *out) {
    auto &frame = m->frames[m->next];
    if (!(frame.dwFlags & WHDR_DONE)) return 0;
    if (frame.dwBytesRecorded != frame.dwBufferLength) return -1;
    for (auto sample : m->samples[m->next]) *out++ = sample / 32768.f;
    m->next = (m->next + 1) % 32;
    return waveInAddBuffer(m->handle, &frame, sizeof(frame)) ? -1 : 1;
}

extern "C" void mic_close(Mic *m) { delete m; }
#endif
