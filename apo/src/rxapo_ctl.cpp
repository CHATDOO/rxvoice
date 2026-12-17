// rxapo-ctl - controller for the rxvoice APO (shared memory + settings file).
//
//   rxapo-ctl status [--json] [--watch]
//   rxapo-ctl enable | disable
//   rxapo-ctl set-preset leger|normal|fort
//   rxapo-ctl set name=value [name=value ...]     (name or numeric id)
//   rxapo-ctl unset name [...] | reset            (remove overrides / all)
//   rxapo-ctl params                              (list parameters)
//
// Exit codes: 0 ok, 1 usage/error, 2 APO not running (status only).
// Settings are applied live through shared memory when the APO is loaded and
// always persisted to %ProgramData%\rxvoice-apo\settings.txt (read by the APO
// when audiodg starts).
#include <windows.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "rxapo_shared.h"

typedef uint32_t(__cdecl* PFN_count)(void);
typedef const char*(__cdecl* PFN_name)(uint32_t);
typedef int32_t(__cdecl* PFN_range)(uint32_t, float*, float*, float*);
typedef const char*(__cdecl* PFN_ver)(void);

static PFN_count p_count;
static PFN_name p_name;
static PFN_range p_range;
static PFN_ver p_ver;

// Parameter names come from rxvoice itself (exported by rxvoice_apo.dll that
// sits next to this exe). Loading the DLL does not load the model.
static void LoadParamApi()
{
    wchar_t path[MAX_PATH];
    DWORD n = GetModuleFileNameW(nullptr, path, MAX_PATH);
    if (!n || n >= MAX_PATH) return;
    wchar_t* slash = wcsrchr(path, L'\\');
    if (!slash) return;
    wcscpy_s(slash + 1, MAX_PATH - (slash + 1 - path), L"rxvoice_apo.dll");
    HMODULE h = LoadLibraryExW(path, nullptr, LOAD_WITH_ALTERED_SEARCH_PATH);
    if (!h) return;
    p_count = (PFN_count)GetProcAddress(h, "rxv_param_count");
    p_name = (PFN_name)GetProcAddress(h, "rxv_param_name");
    p_range = (PFN_range)GetProcAddress(h, "rxv_param_range");
    p_ver = (PFN_ver)GetProcAddress(h, "rxv_version");
}

static const char* ParamName(uint32_t id)
{
    if (p_name) {
        const char* s = p_name(id);
        if (s) return s;
    }
    return "?";
}

static bool ParseParam(const char* s, uint32_t* id)
{
    char* end = nullptr;
    unsigned long v = strtoul(s, &end, 10);
    if (end && *end == 0 && end != s) {
        *id = (uint32_t)v;
        return v < RXV_P_COUNT;
    }
    if (!p_count || !p_name) return false;
    for (uint32_t i = 0; i < p_count(); i++) {
        const char* n = p_name(i);
        if (n && _stricmp(n, s) == 0) {
            *id = i;
            return true;
        }
    }
    return false;
}

static const char* PresetName(uint32_t p) { return p == 0 ? "leger" : p == 1 ? "normal" : p == 2 ? "fort" : "?"; }

static bool ParsePreset(const char* s, uint32_t* p)
{
    if (!_stricmp(s, "leger") || !_stricmp(s, "light") || !strcmp(s, "0")) *p = 0;
    else if (!_stricmp(s, "normal") || !strcmp(s, "1")) *p = 1;
    else if (!_stricmp(s, "fort") || !_stricmp(s, "strong") || !strcmp(s, "2")) *p = 2;
    else return false;
    return true;
}

static bool SaveSettingsFile(const RxApoSettings& s)
{
    wchar_t dir[MAX_PATH], path[MAX_PATH], tmp[MAX_PATH];
    rxapo_data_dir(dir, MAX_PATH);
    CreateDirectoryW(dir, nullptr);
    swprintf_s(path, L"%s\\%s", dir, RXAPO_SETTINGS_NAME);
    swprintf_s(tmp, L"%s\\%s.tmp", dir, RXAPO_SETTINGS_NAME);
    FILE* f = nullptr;
    if (_wfopen_s(&f, tmp, L"wb") || !f) return false;
    fprintf(f, "# rxvoice APO settings (written by rxapo-ctl)\r\nenabled %u\r\npreset %u\r\n", s.enabled, s.preset);
    for (uint32_t i = 0; i < s.override_count && i < RXAPO_MAX_OVERRIDES; i++)
        fprintf(f, "param %u %.9g # %s\r\n", s.overrides[i].id, s.overrides[i].value, ParamName(s.overrides[i].id));
    fclose(f);
    return MoveFileExW(tmp, path, MOVEFILE_REPLACE_EXISTING) != 0;
}

struct Ctx {
    RxApoMapping map;
    bool live = false;
};

static RxApoSettings LoadCurrent(Ctx& c)
{
    RxApoSettings s;
    rxapo_default_settings(&s);
    if (c.live && rxapo_seq_read(&c.map.view->settings_seq, &c.map.view->settings, &s, sizeof(s), nullptr)) return s;
    rxapo_load_settings_file(&s);
    return s;
}

static int Commit(Ctx& c, const RxApoSettings& s)
{
    bool liveOk = false;
    if (c.live) {
        RxApoShared* sh = c.map.view;
        LONG64 tok = rxapo_seq_begin_blocking(&sh->settings_seq, 200);
        memcpy((void*)&sh->settings, &s, sizeof(s));
        rxapo_seq_end(&sh->settings_seq, tok);
        liveOk = true;
    }
    bool fileOk = SaveSettingsFile(s);
    printf("%s%s\n", liveOk ? "applique en direct" : "APO non charge: pas d'application directe",
           fileOk ? ", enregistre" : ", ATTENTION: settings.txt non ecrit (droits sur ProgramData\\rxvoice-apo ?)");
    return (liveOk || fileOk) ? 0 : 1;
}

static void SetOverride(RxApoSettings& s, uint32_t id, float v)
{
    for (uint32_t i = 0; i < s.override_count; i++)
        if (s.overrides[i].id == id) {
            s.overrides[i].value = v;
            return;
        }
    if (s.override_count < RXAPO_MAX_OVERRIDES) {
        s.overrides[s.override_count].id = id;
        s.overrides[s.override_count].value = v;
        s.override_count++;
    }
}

static void RemoveOverride(RxApoSettings& s, uint32_t id)
{
    uint32_t w = 0;
    for (uint32_t i = 0; i < s.override_count; i++)
        if (s.overrides[i].id != id) s.overrides[w++] = s.overrides[i];
    s.override_count = w;
}

static int Status(Ctx& c, bool json)
{
    RxApoSettings set = LoadCurrent(c);
    RxApoStatus st;
    memset(&st, 0, sizeof(st));
    long long age = -1, beats = 0, locked = 0, alive = 0;
    bool haveSt = false;
    if (c.live) {
        RxApoShared* sh = c.map.view;
        haveSt = rxapo_seq_read(&sh->status_seq, &sh->status, &st, sizeof(st), nullptr);
        LONG64 hb = sh->heartbeat_tick_ms;
        if (hb) age = (long long)(GetTickCount64() - (ULONGLONG)hb);
        beats = sh->heartbeat_count;
        locked = sh->instances_locked;
        alive = sh->instances_alive;
    }
    bool running = c.live && age >= 0 && age < 2000; // audiodg beats every ~10 ms while a mic stream is open
    if (json) {
        printf("{\"shm\":%s,\"where\":\"", c.live ? "true" : "false");
        for (const wchar_t* p = c.map.where; *p; p++) printf(*p == L'\\' ? "\\\\" : "%lc", *p);
        printf("\",\"running\":%s,\"heartbeat_age_ms\":%lld,\"heartbeat_count\":%lld,\"instances\":%lld,"
               "\"instances_locked\":%lld,",
               running ? "true" : "false", age, beats, alive, locked);
        printf("\"settings\":{\"enabled\":%u,\"preset\":\"%s\",\"overrides\":{", set.enabled, PresetName(set.preset));
        for (uint32_t i = 0; i < set.override_count; i++)
            printf("%s\"%s\":%.6g", i ? "," : "", ParamName(set.overrides[i].id), set.overrides[i].value);
        printf("}}");
        if (haveSt) {
            const RxvMeters& m = st.meters;
            printf(",\"status\":{\"pid\":%u,\"state\":%u,\"rx_ok\":%s,\"passthrough\":%s,\"bypassed\":%s,"
                   "\"sample_rate\":%u,\"channels\":%u,\"frames\":%u,\"max_frames\":%u,\"latency_samples\":%u,"
                   "\"process_calls\":%llu,\"errors\":%llu,\"cpu_pct\":%.3f,\"cpu_peak_pct\":%.3f},",
                   st.pid, st.state, (st.state & RXAPO_STATE_RX_OK) ? "true" : "false",
                   (st.state & RXAPO_STATE_PASSTHROUGH) ? "true" : "false",
                   (st.state & RXAPO_STATE_BYPASSED) ? "true" : "false", st.sample_rate, st.channels, st.last_frames,
                   st.max_frames, st.latency_samples, (unsigned long long)st.process_calls,
                   (unsigned long long)st.error_count, st.cpu_pct, st.cpu_peak_pct);
            printf("\"meters\":{\"in_peak_db\":%.2f,\"in_rms_db\":%.2f,\"out_peak_db\":%.2f,\"out_rms_db\":%.2f,"
                   "\"gr_expander_db\":%.2f,\"gr_deesser_db\":%.2f,\"gr_compressor_db\":%.2f,\"gr_limiter_db\":%.2f,"
                   "\"gr_total_db\":%.2f,\"noise_floor_db\":%.2f,\"ns_reduction_db\":%.2f,\"ns_lsnr_db\":%.2f,"
                   "\"agc_gain_db\":%.2f,\"voice_active\":%.0f,\"underruns\":%.0f,\"ns_errors\":%.0f}",
                   m.in_peak_db, m.in_rms_db, m.out_peak_db, m.out_rms_db, m.gr_expander_db, m.gr_deesser_db,
                   m.gr_compressor_db, m.gr_limiter_db, m.gr_total_db, m.noise_floor_db, m.ns_reduction_db,
                   m.ns_lsnr_db, m.agc_gain_db, m.voice_active, m.underruns, m.ns_errors);
        }
        printf("}\n");
        return running ? 0 : 2;
    }
    if (!c.live) printf("APO : non charge (memoire partagee absente)\n");
    else
        printf("APO : %s  (battement il y a %lld ms, %lld appels, %lld instance(s), %lld verrouillee(s))\n",
               running ? "ACTIF" : "charge mais inactif (aucun flux micro ouvert ?)", age, beats, alive, locked);
    if (c.live) wprintf(L"canal : %s\n", c.map.where);
    printf("reglages : %s, preset %s", set.enabled ? "active" : "DESACTIVE (bypass)", PresetName(set.preset));
    for (uint32_t i = 0; i < set.override_count; i++)
        printf("%s%s=%g", i ? ", " : " | ", ParamName(set.overrides[i].id), set.overrides[i].value);
    printf("\n");
    if (haveSt && st.sample_rate) {
        const RxvMeters& m = st.meters;
        printf("flux : %u Hz, %u canal(aux), %u trames/appel, latence %u ech. (%.1f ms), CPU %.2f %% (pic %.2f %%)\n",
               st.sample_rate, st.channels, st.last_frames, st.latency_samples,
               st.latency_samples * 1000.0 / st.sample_rate, st.cpu_pct, st.cpu_peak_pct);
        printf("etat : rxvoice %s%s%s, erreurs %llu\n", (st.state & RXAPO_STATE_RX_OK) ? "OK" : "KO",
               (st.state & RXAPO_STATE_PASSTHROUGH) ? ", PASSTHROUGH (secours)" : "",
               (st.state & RXAPO_STATE_BYPASSED) ? ", bypass" : "", (unsigned long long)st.error_count);
        printf("niveaux : entree %.1f / %.1f dBFS (crete/RMS), sortie %.1f / %.1f dBFS, bruit de fond %.1f dBFS\n",
               m.in_peak_db, m.in_rms_db, m.out_peak_db, m.out_rms_db, m.noise_floor_db);
        printf("reduction : NS %.1f dB, expandeur %.1f, de-esser %.1f, compresseur %.1f, limiteur %.1f dB, voix %s\n",
               m.ns_reduction_db, m.gr_expander_db, m.gr_deesser_db, m.gr_compressor_db, m.gr_limiter_db,
               m.voice_active > 0.5f ? "oui" : "non");
    }
    return running ? 0 : 2;
}

static void Usage()
{
    printf("rxapo-ctl status [--json] [--watch]\n"
           "rxapo-ctl enable | disable\n"
           "rxapo-ctl set-preset leger|normal|fort\n"
           "rxapo-ctl set nom=valeur [nom=valeur ...]\n"
           "rxapo-ctl unset nom [...] | reset\n"
           "rxapo-ctl params\n");
}

int main(int argc, char** argv)
{
    LoadParamApi();
    if (argc < 2) {
        Usage();
        return 1;
    }
    const char* cmd = argv[1];
    Ctx c;
    c.live = rxapo_map_open(&c.map);

    if (!strcmp(cmd, "status")) {
        bool json = false, watch = false;
        for (int i = 2; i < argc; i++) {
            if (!strcmp(argv[i], "--json")) json = true;
            else if (!strcmp(argv[i], "--watch")) watch = true;
        }
        if (!watch) return Status(c, json);
        for (;;) {
            if (!c.live) c.live = rxapo_map_open(&c.map);
            if (!json) printf("\x1b[2J\x1b[H");
            Status(c, json);
            fflush(stdout);
            Sleep(500);
        }
    }
    if (!strcmp(cmd, "params")) {
        if (!p_count) {
            printf("rxvoice_apo.dll introuvable a cote de rxapo-ctl.exe\n");
            return 1;
        }
        if (p_ver) printf("%s\n", p_ver());
        for (uint32_t i = 0; i < p_count(); i++) {
            float mn = 0, mx = 0, def = 0;
            p_range(i, &mn, &mx, &def);
            printf("%2u  %-22s [%g .. %g] defaut %g\n", i, ParamName(i), mn, mx, def);
        }
        return 0;
    }

    RxApoSettings s = LoadCurrent(c);
    if (!strcmp(cmd, "enable") || !strcmp(cmd, "disable")) {
        s.enabled = !strcmp(cmd, "enable") ? 1 : 0;
    } else if (!strcmp(cmd, "set-preset")) {
        if (argc < 3 || !ParsePreset(argv[2], &s.preset)) {
            printf("preset attendu : leger|normal|fort\n");
            return 1;
        }
    } else if (!strcmp(cmd, "set")) {
        if (argc < 3) {
            Usage();
            return 1;
        }
        for (int i = 2; i < argc; i++) {
            char buf[128];
            strncpy_s(buf, argv[i], _TRUNCATE);
            char* eq = strchr(buf, '=');
            if (!eq) {
                printf("format attendu nom=valeur : %s\n", argv[i]);
                return 1;
            }
            *eq = 0;
            uint32_t id;
            if (!ParseParam(buf, &id)) {
                printf("parametre inconnu : %s (voir rxapo-ctl params)\n", buf);
                return 1;
            }
            char* end = nullptr;
            float v = strtof(eq + 1, &end);
            if (!end || *end) {
                printf("valeur invalide : %s\n", eq + 1);
                return 1;
            }
            if (p_range) {
                float mn = 0, mx = 0, def = 0;
                if (p_range(id, &mn, &mx, &def) == 0 && (v < mn || v > mx)) {
                    printf("%s hors plage [%g .. %g]\n", ParamName(id), mn, mx);
                    return 1;
                }
            }
            if (s.override_count >= RXAPO_MAX_OVERRIDES) {
                bool found = false;
                for (uint32_t k = 0; k < s.override_count; k++) found |= s.overrides[k].id == id;
                if (!found) {
                    printf("trop de surcharges (%d max)\n", RXAPO_MAX_OVERRIDES);
                    return 1;
                }
            }
            SetOverride(s, id, v);
        }
    } else if (!strcmp(cmd, "unset")) {
        for (int i = 2; i < argc; i++) {
            uint32_t id;
            if (!ParseParam(argv[i], &id)) {
                printf("parametre inconnu : %s\n", argv[i]);
                return 1;
            }
            RemoveOverride(s, id);
        }
    } else if (!strcmp(cmd, "reset")) {
        s.override_count = 0;
    } else {
        Usage();
        return 1;
    }
    return Commit(c, s);
}
