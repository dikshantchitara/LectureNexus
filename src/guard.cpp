// When a graphics driver fails, or runs out of memory, ggml throws. A throw that reaches Rust ends
// the whole app, with the lecture that is being recorded. The linker puts these functions in the
// place of Whisper's own (--wrap, see build.rs), so that the engine gets an error instead, and goes
// on with the processor.
// On 64-bit Windows, a structure that is passed by value arrives as a pointer to a copy. So the
// parameters are passed on without knowing what is in them.
extern "C" {
void *__real_whisper_init_from_file_with_params_no_state(const char *path, void *params);
void *__real_whisper_init_state(void *context);
int __real_whisper_full_with_state(void *context, void *state, void *params, const float *samples, int count);

void *__wrap_whisper_init_from_file_with_params_no_state(const char *path, void *params) {
    try { return __real_whisper_init_from_file_with_params_no_state(path, params); } catch (...) { return nullptr; }
}

void *__wrap_whisper_init_state(void *context) {
    try { return __real_whisper_init_state(context); } catch (...) { return nullptr; }
}

int __wrap_whisper_full_with_state(void *context, void *state, void *params, const float *samples, int count) {
    try { return __real_whisper_full_with_state(context, state, params, samples, count); } catch (...) { return -100; }
}
}
