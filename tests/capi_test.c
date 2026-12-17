/* Smoke test of the C ABI (MSVC): build with tests\build_capi_test.cmd */
#include <stdio.h>
#include <math.h>
#include <stdlib.h>
#include "rxvoice.h"

int main(void) {
    printf("%s\n", rxv_version());
    RxVoice* h = rxv_create();
    if (!h) { printf("create failed\n"); return 1; }
    if (rxv_set_preset(h, RXV_PRESET_NORMAL) != 0) return 2;
    if (rxv_set_param(h, RXV_P_EQ_PRESET, 1.0f) != 0) return 3;
    if (rxv_set_param(h, 999, 1.0f) != -2) return 4;
    float lo, hi, def;
    rxv_param_range(RXV_P_LIM_CEILING_DB, &lo, &hi, &def);
    printf("%u params, %s range [%g..%g] def %g\n", rxv_param_count(), rxv_param_name(RXV_P_LIM_CEILING_DB), lo, hi, def);
    rxv_prepare(h, 44100);
    /* 2 s stereo 44.1k, 441-frame buffers, in place */
    const unsigned ch = 2, fr = 441;
    float* buf = (float*)malloc(sizeof(float) * fr * ch);
    unsigned long long n = 0; float peak = 0; int bad = 0;
    for (int b = 0; b < 200; b++) {
        for (unsigned i = 0; i < fr; i++) {
            float v = 0.3f * sinf(2.0f * 3.14159265f * 220.0f * (float)(n + i) / 44100.0f) + 0.05f * ((float)rand() / RAND_MAX - 0.5f);
            buf[i * ch] = v; buf[i * ch + 1] = v;
        }
        if (rxv_process(h, buf, buf, fr, ch, 44100) != 0) { printf("process failed\n"); return 5; }
        for (unsigned i = 0; i < fr * ch; i++) { if (!isfinite(buf[i])) bad++; if (fabsf(buf[i]) > peak) peak = fabsf(buf[i]); }
        n += fr;
    }
    RxvMeters m;
    rxv_get_meters(h, &m);
    printf("latency %u samples (%.2f ms) | out peak %.2f dBFS | in %.1f dB out %.1f dB | NS -%.1f dB | non-finite %d\n",
           rxv_get_latency_samples(h), rxv_get_latency_ms(h), 20.0f * log10f(peak + 1e-9f), m.in_peak_db, m.out_peak_db, m.ns_reduction_db, bad);
    rxv_destroy(h);
    free(buf);
    printf("OK\n");
    return bad ? 6 : 0;
}
