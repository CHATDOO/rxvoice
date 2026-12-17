// rxapo-test - in-process host harness for rxvoice_apo.dll (no install needed).
//
//   rxapo-test <rxvoice_apo.dll> <in.wav> <ref.wav> <rxapo-ctl.exe> <outdir> [--check-reg <file.reg>]
//
// ref.wav = `rxvoice-cli process in.wav ref.wav --preset normal` (480-frame
// blocks, latency compensated). Uses a private shared-memory name and data dir
// (RXAPO_SHM_NAME / RXAPO_DATA_DIR) so it never touches a live APO.
#include <windows.h>
#include <objbase.h>
#include <mmreg.h>
#include <ks.h>
#include <ksmedia.h>
#include <audioenginebaseapo.h>
#include <audiomediatype.h>
#include <stdio.h>
#include <math.h>
#include <string>
#include <vector>
#include "rxapo_shared.h"

class DECLSPEC_UUID("9D47ECE5-1D24-4C2C-9B6C-A3AACB6FC62A") RxVoiceApo;

static int g_fail = 0;
#define CHECK(cond, ...)                                                                                              \
    do {                                                                                                              \
        if (cond) {                                                                                                   \
            printf("  [OK]   ");                                                                                      \
        } else {                                                                                                      \
            printf("  [FAIL] ");                                                                                      \
            g_fail++;                                                                                                 \
        }                                                                                                             \
        printf(__VA_ARGS__);                                                                                          \
        printf("\n");                                                                                                 \
    } while (0)

// ---------------------------------------------------------------------------
// WAV

static bool ReadWav(const wchar_t* path, std::vector<float>& data, int& ch, int& rate)
{
    FILE* f = nullptr;
    if (_wfopen_s(&f, path, L"rb") || !f) return false;
    std::vector<uint8_t> b;
    fseek(f, 0, SEEK_END);
    long n = ftell(f);
    fseek(f, 0, SEEK_SET);
    b.resize(n);
    fread(b.data(), 1, n, f);
    fclose(f);
    if (n < 12 || memcmp(b.data(), "RIFF", 4) || memcmp(b.data() + 8, "WAVE", 4)) return false;
    int fmtTag = 0, bits = 0;
    size_t p = 12;
    const uint8_t* pcm = nullptr;
    size_t pcmLen = 0;
    while (p + 8 <= (size_t)n) {
        uint32_t len = *(uint32_t*)(b.data() + p + 4);
        const uint8_t* c = b.data() + p + 8;
        if (!memcmp(b.data() + p, "fmt ", 4)) {
            fmtTag = *(uint16_t*)c;
            ch = *(uint16_t*)(c + 2);
            rate = *(uint32_t*)(c + 4);
            bits = *(uint16_t*)(c + 14);
            if (fmtTag == 0xFFFE) fmtTag = *(uint16_t*)(c + 24);
        } else if (!memcmp(b.data() + p, "data", 4)) {
            pcm = c;
            pcmLen = len;
        }
        p += 8 + len + (len & 1);
    }
    if (!pcm) return false;
    if (fmtTag == 3 && bits == 32) {
        data.assign((const float*)pcm, (const float*)pcm + pcmLen / 4);
    } else if (fmtTag == 1 && bits == 16) {
        data.resize(pcmLen / 2);
        for (size_t i = 0; i < data.size(); i++) data[i] = ((const int16_t*)pcm)[i] / 32768.0f;
    } else {
        return false;
    }
    return true;
}

static void WriteWav(const std::wstring& path, const std::vector<float>& d, int ch, int rate)
{
    FILE* f = nullptr;
    if (_wfopen_s(&f, path.c_str(), L"wb") || !f) return;
    uint32_t dataLen = (uint32_t)(d.size() * 4);
    uint32_t riff = 36 + dataLen;
    uint16_t tag = 3, c = (uint16_t)ch, ba = (uint16_t)(4 * ch), bits = 32;
    uint32_t r = rate, br = rate * 4 * ch, fl = 16;
    fwrite("RIFF", 1, 4, f);
    fwrite(&riff, 4, 1, f);
    fwrite("WAVEfmt ", 1, 8, f);
    fwrite(&fl, 4, 1, f);
    fwrite(&tag, 2, 1, f);
    fwrite(&c, 2, 1, f);
    fwrite(&r, 4, 1, f);
    fwrite(&br, 4, 1, f);
    fwrite(&ba, 2, 1, f);
    fwrite(&bits, 2, 1, f);
    fwrite("data", 1, 4, f);
    fwrite(&dataLen, 4, 1, f);
    fwrite(d.data(), 4, d.size(), f);
    fclose(f);
}

// ---------------------------------------------------------------------------
// APO host

typedef HRESULT(STDAPICALLTYPE* PFN_GetClassObject)(REFCLSID, REFIID, void**);
typedef const APO_REG_PROPERTIES*(STDAPICALLTYPE* PFN_RegProps)();
static IClassFactory* g_factory = nullptr;
static PFN_RegProps g_regProps = nullptr;

static WAVEFORMATEXTENSIBLE FloatFormat(int ch, int rate, bool pcm16 = false)
{
    WAVEFORMATEXTENSIBLE w = {};
    w.Format.wFormatTag = WAVE_FORMAT_EXTENSIBLE;
    w.Format.nChannels = (WORD)ch;
    w.Format.nSamplesPerSec = rate;
    w.Format.wBitsPerSample = pcm16 ? 16 : 32;
    w.Format.nBlockAlign = (WORD)(ch * w.Format.wBitsPerSample / 8);
    w.Format.nAvgBytesPerSec = rate * w.Format.nBlockAlign;
    w.Format.cbSize = sizeof(WAVEFORMATEXTENSIBLE) - sizeof(WAVEFORMATEX);
    w.Samples.wValidBitsPerSample = w.Format.wBitsPerSample;
    w.dwChannelMask = ch == 1 ? KSAUDIO_SPEAKER_MONO : KSAUDIO_SPEAKER_STEREO;
    w.SubFormat = pcm16 ? KSDATAFORMAT_SUBTYPE_PCM : KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
    return w;
}

struct Host {
    IAudioProcessingObject* apo = nullptr;
    IAudioProcessingObjectRT* rt = nullptr;
    IAudioProcessingObjectConfiguration* cfg = nullptr;
    IAudioMediaType* mt = nullptr;
    int ch = 1, rate = 48000;
    UINT32 maxFrames = 480;
    bool inplace = true;
    std::vector<float> inBuf, outBuf;

    bool Open(int channels, int sampleRate, UINT32 maxF, bool inPlace)
    {
        ch = channels;
        rate = sampleRate;
        maxFrames = maxF;
        inplace = inPlace;
        if (FAILED(g_factory->CreateInstance(nullptr, __uuidof(IAudioProcessingObject), (void**)&apo))) return false;
        apo->QueryInterface(__uuidof(IAudioProcessingObjectRT), (void**)&rt);
        apo->QueryInterface(__uuidof(IAudioProcessingObjectConfiguration), (void**)&cfg);
        if (!rt || !cfg) return false;
        APOInitSystemEffects2 init = {};
        init.APOInit.cbSize = sizeof(init);
        init.APOInit.clsid = __uuidof(RxVoiceApo);
        init.AudioProcessingMode = AUDIO_SIGNALPROCESSINGMODE_DEFAULT;
        if (FAILED(apo->Initialize(sizeof(init), (BYTE*)&init))) return false;
        WAVEFORMATEXTENSIBLE w = FloatFormat(ch, rate);
        if (FAILED(CreateAudioMediaType(&w.Format, sizeof(w), &mt))) return false;
        IAudioMediaType* sup = nullptr;
        HRESULT hr = apo->IsInputFormatSupported(nullptr, mt, &sup);
        if (sup) sup->Release();
        if (hr != S_OK) return false;
        inBuf.assign((size_t)maxFrames * ch, 0.f);
        outBuf.assign((size_t)maxFrames * ch, 0.f);
        APO_CONNECTION_DESCRIPTOR din = {APO_CONNECTION_BUFFER_TYPE_EXTERNAL, (UINT_PTR)inBuf.data(), maxFrames, mt,
                                         APO_CONNECTION_DESCRIPTOR_SIGNATURE};
        APO_CONNECTION_DESCRIPTOR dout = din;
        dout.pBuffer = (UINT_PTR)(inplace ? inBuf.data() : outBuf.data());
        APO_CONNECTION_DESCRIPTOR* pin = &din;
        APO_CONNECTION_DESCRIPTOR* pout = &dout;
        hr = cfg->LockForProcess(1, &pin, 1, &pout);
        if (FAILED(hr)) {
            printf("  LockForProcess hr=0x%08lx\n", hr);
            return false;
        }
        return true;
    }

    // processes `frames` frames from x (interleaved) into y
    void Process(const float* x, float* y, UINT32 frames, bool silent = false)
    {
        memcpy(inBuf.data(), x, (size_t)frames * ch * sizeof(float));
        APO_CONNECTION_PROPERTY pin = {(UINT_PTR)inBuf.data(), frames, silent ? BUFFER_SILENT : BUFFER_VALID,
                                       APO_CONNECTION_PROPERTY_SIGNATURE};
        float* ob = inplace ? inBuf.data() : outBuf.data();
        APO_CONNECTION_PROPERTY pout = {(UINT_PTR)ob, 0, BUFFER_INVALID, APO_CONNECTION_PROPERTY_SIGNATURE};
        APO_CONNECTION_PROPERTY* a = &pin;
        APO_CONNECTION_PROPERTY* b = &pout;
        rt->APOProcess(1, &a, 1, &b);
        if (pout.u32ValidFrameCount != frames || pout.u32BufferFlags != BUFFER_VALID) {
            static bool once = false;
            if (!once) printf("  [FAIL] sortie: %u trames, flags %d\n", pout.u32ValidFrameCount, pout.u32BufferFlags);
            once = true;
            g_fail++;
        }
        memcpy(y, ob, (size_t)frames * ch * sizeof(float));
    }

    UINT32 LatencySamples()
    {
        HNSTIME t = 0;
        apo->GetLatency(&t);
        return (UINT32)((double)t * rate / 1e7 + 0.5);
    }

    void Close()
    {
        if (cfg) cfg->UnlockForProcess();
        if (mt) mt->Release();
        if (cfg) cfg->Release();
        if (rt) rt->Release();
        if (apo) apo->Release();
        apo = nullptr;
        rt = nullptr;
        cfg = nullptr;
        mt = nullptr;
    }
};

// ---------------------------------------------------------------------------
// comparison

struct Cmp {
    int lag = 0;
    double maxAbs = 0, errDb = 0;
};

// diff of y[lag + i] vs ref[i]; picks the best lag around `expected` (+-search)
static Cmp Compare(const std::vector<float>& y, const std::vector<float>& ref, int expected, int search)
{
    // 1) best lag on a 3 s window, 2) full-length metrics at that lag
    Cmp best;
    double bestE = 1e300;
    size_t w0 = ref.size() > 4 * 48000 ? 48000 : 0, wn = std::min<size_t>(ref.size() - w0, 3 * 48000);
    for (int lag = expected - search; lag <= expected + search; lag++) {
        if (lag < 0 || lag + w0 + wn > y.size()) continue;
        double e = 0;
        for (size_t i = w0; i < w0 + wn; i++) {
            double d = (double)y[lag + i] - ref[i];
            e += d * d;
        }
        if (e < bestE) {
            bestE = e;
            best.lag = lag;
        }
    }
    double e = 0, s = 0, mx = 0;
    size_t n = std::min(ref.size(), y.size() - best.lag);
    for (size_t i = 0; i < n; i++) {
        double d = (double)y[best.lag + i] - ref[i];
        e += d * d;
        s += (double)ref[i] * ref[i];
        if (fabs(d) > mx) mx = fabs(d);
    }
    best.maxAbs = mx;
    best.errDb = 10 * log10((e + 1e-30) / (s + 1e-30));
    return best;
}

// runs the whole file through the APO, mono in -> channel 0 out (+1 s flush)
static std::vector<float> RunFile(Host& h, const std::vector<float>& mono, const std::vector<UINT32>& pattern,
                                  bool* chanMismatch)
{
    size_t frames = mono.size() + h.rate;
    std::vector<float> xin(frames * h.ch, 0.f), y0(frames, 0.f), blk(h.maxFrames * h.ch);
    for (size_t i = 0; i < mono.size(); i++)
        for (int c = 0; c < h.ch; c++) xin[i * h.ch + c] = mono[i];
    size_t pos = 0, k = 0;
    if (chanMismatch) *chanMismatch = false;
    while (pos < frames) {
        UINT32 n = pattern[k++ % pattern.size()];
        if (pos + n > frames) n = (UINT32)(frames - pos);
        h.Process(&xin[pos * h.ch], blk.data(), n);
        for (UINT32 i = 0; i < n; i++) {
            y0[pos + i] = blk[(size_t)i * h.ch];
            for (int c = 1; c < h.ch; c++)
                if (blk[(size_t)i * h.ch + c] != blk[(size_t)i * h.ch] && chanMismatch) *chanMismatch = true;
        }
        pos += n;
    }
    return y0;
}

// ---------------------------------------------------------------------------
// aggregation check: a minimal controlling unknown

struct Outer : IUnknown {
    LONG ref = 1;
    IUnknown* inner = nullptr;
    STDMETHOD(QueryInterface)(REFIID riid, void** ppv) override
    {
        if (riid == __uuidof(IUnknown)) {
            *ppv = this;
            AddRef();
            return S_OK;
        }
        return inner->QueryInterface(riid, ppv);
    }
    STDMETHOD_(ULONG, AddRef)() override { return InterlockedIncrement(&ref); }
    STDMETHOD_(ULONG, Release)() override { return InterlockedDecrement(&ref); }
};

// ---------------------------------------------------------------------------
// controller (child process)

static int RunCtl(const std::wstring& ctl, const std::wstring& args, std::string* out)
{
    SECURITY_ATTRIBUTES sa = {sizeof(sa), nullptr, TRUE};
    HANDLE rd, wr;
    CreatePipe(&rd, &wr, &sa, 0);
    SetHandleInformation(rd, HANDLE_FLAG_INHERIT, 0);
    STARTUPINFOW si = {sizeof(si)};
    si.dwFlags = STARTF_USESTDHANDLES;
    si.hStdOutput = wr;
    si.hStdError = wr;
    PROCESS_INFORMATION pi = {};
    std::wstring cmd = L"\"" + ctl + L"\" " + args;
    if (!CreateProcessW(nullptr, &cmd[0], nullptr, nullptr, TRUE, CREATE_NO_WINDOW, nullptr, nullptr, &si, &pi)) {
        CloseHandle(rd);
        CloseHandle(wr);
        return -1;
    }
    CloseHandle(wr);
    std::string s;
    char buf[4096];
    DWORD got;
    while (ReadFile(rd, buf, sizeof(buf), &got, nullptr) && got) s.append(buf, got);
    WaitForSingleObject(pi.hProcess, 10000);
    DWORD code = 1;
    GetExitCodeProcess(pi.hProcess, &code);
    CloseHandle(pi.hProcess);
    CloseHandle(pi.hThread);
    CloseHandle(rd);
    if (out) *out = s;
    return (int)code;
}

// ---------------------------------------------------------------------------
// .reg check

static std::wstring ReadRegFile(const wchar_t* path)
{
    FILE* f = nullptr;
    if (_wfopen_s(&f, path, L"rb") || !f) return L"";
    fseek(f, 0, SEEK_END);
    long n = ftell(f);
    fseek(f, 0, SEEK_SET);
    std::vector<char> b(n + 2, 0);
    fread(b.data(), 1, n, f);
    fclose(f);
    const wchar_t* w = (const wchar_t*)b.data();
    if (n >= 2 && (unsigned char)b[0] == 0xFF && (unsigned char)b[1] == 0xFE) w++;
    return std::wstring(w);
}

static bool RegValue(const std::wstring& reg, const std::wstring& section, const std::wstring& name, std::wstring* v)
{
    size_t s = reg.find(L"[" + section + L"]");
    if (s == std::wstring::npos) return false;
    size_t e = reg.find(L"\n[", s + 1);
    std::wstring body = reg.substr(s, e == std::wstring::npos ? std::wstring::npos : e - s);
    std::wstring key = (name == L"@" ? L"@=" : L"\"" + name + L"\"=");
    size_t p = body.find(L"\n" + key);
    if (p == std::wstring::npos) return false;
    p += 1 + key.size();
    size_t q = body.find_first_of(L"\r\n", p);
    *v = body.substr(p, q == std::wstring::npos ? std::wstring::npos : q - p);
    return true;
}

static std::wstring Dword(UINT32 x)
{
    wchar_t b[32];
    swprintf_s(b, L"dword:%08x", x);
    return b;
}

static std::wstring Quoted(const wchar_t* s)
{
    std::wstring r = L"\"";
    for (; *s; s++) {
        if (*s == L'\\' || *s == L'"') r += L'\\';
        r += *s;
    }
    return r + L"\"";
}

static std::wstring GuidStr(const GUID& g)
{
    wchar_t b[64];
    StringFromGUID2(g, b, 64);
    return b;
}

static void CheckReg(const wchar_t* path)
{
    printf("\n== Registre COM/APO genere (%ls)\n", path);
    std::wstring reg = ReadRegFile(path);
    CHECK(!reg.empty() && reg.find(L"Windows Registry Editor Version 5.00") == 0, "fichier .reg lisible (UTF-16, en-tete)");
    const APO_REG_PROPERTIES* p = g_regProps();
    std::wstring clsid = GuidStr(p->clsid);
    std::wstring apoKey = L"HKEY_LOCAL_MACHINE\\SOFTWARE\\Classes\\AudioEngine\\AudioProcessingObjects\\" + clsid;
    std::wstring clsKey = L"HKEY_LOCAL_MACHINE\\SOFTWARE\\Classes\\CLSID\\" + clsid;
    struct {
        const wchar_t* name;
        std::wstring want;
    } items[] = {
        {L"FriendlyName", Quoted(p->szFriendlyName)},
        {L"Copyright", Quoted(p->szCopyrightInfo)},
        {L"MajorVersion", Dword(p->u32MajorVersion)},
        {L"MinorVersion", Dword(p->u32MinorVersion)},
        {L"Flags", Dword((UINT32)p->Flags)},
        {L"MinInputConnections", Dword(p->u32MinInputConnections)},
        {L"MaxInputConnections", Dword(p->u32MaxInputConnections)},
        {L"MinOutputConnections", Dword(p->u32MinOutputConnections)},
        {L"MaxOutputConnections", Dword(p->u32MaxOutputConnections)},
        {L"MaxInstances", Dword(p->u32MaxInstances)},
        {L"NumAPOInterfaces", Dword(p->u32NumAPOInterfaces)},
        {L"APOInterface0", L"\"" + GuidStr(p->iidAPOInterfaceList[0]) + L"\""},
    };
    for (auto& it : items) {
        std::wstring v;
        bool ok = RegValue(reg, apoKey, it.name, &v) && v == it.want;
        CHECK(ok, "AudioProcessingObjects\\%ls = %ls (attendu %ls)", it.name, v.c_str(), it.want.c_str());
    }
    std::wstring v;
    CHECK(RegValue(reg, clsKey + L"\\InprocServer32", L"ThreadingModel", &v) && v == L"\"Both\"",
          "InprocServer32 ThreadingModel = %ls", v.c_str());
    CHECK(RegValue(reg, clsKey + L"\\InprocServer32", L"@", &v) &&
              v.find(L"rxvoice_apo.dll") != std::wstring::npos,
          "InprocServer32 (defaut) = %ls", v.c_str());
}

// ---------------------------------------------------------------------------

int wmain(int argc, wchar_t** argv)
{
    if (argc < 6) {
        printf("usage: rxapo-test <rxvoice_apo.dll> <in.wav> <ref.wav> <rxapo-ctl.exe> <outdir> [--check-reg f.reg]\n");
        return 1;
    }
    const wchar_t* dllPath = argv[1];
    std::wstring ctl = argv[4], outdir = argv[5];
    CreateDirectoryW(outdir.c_str(), nullptr);

    // isolate from any live APO
    wchar_t shmName[64];
    swprintf_s(shmName, L"Local\\rxapo_test_%lu", GetCurrentProcessId());
    SetEnvironmentVariableW(L"RXAPO_SHM_NAME", shmName);
    std::wstring dataDir = outdir + L"\\data";
    CreateDirectoryW(dataDir.c_str(), nullptr);
    DeleteFileW((dataDir + L"\\settings.txt").c_str());
    SetEnvironmentVariableW(L"RXAPO_DATA_DIR", dataDir.c_str());

    CoInitializeEx(nullptr, COINIT_MULTITHREADED);
    printf("== Chargement de %ls\n", dllPath);
    HMODULE dll = LoadLibraryExW(dllPath, nullptr, LOAD_WITH_ALTERED_SEARCH_PATH);
    CHECK(dll != nullptr, "LoadLibrary (err %lu)", dll ? 0 : GetLastError());
    if (!dll) return 1;
    auto gco = (PFN_GetClassObject)GetProcAddress(dll, "DllGetClassObject");
    g_regProps = (PFN_RegProps)GetProcAddress(dll, "rxapo_reg_properties");
    HRESULT hr = gco ? gco(__uuidof(RxVoiceApo), __uuidof(IClassFactory), (void**)&g_factory) : E_FAIL;
    CHECK(SUCCEEDED(hr) && g_factory, "DllGetClassObject(CLSID rxvoice APO) hr=0x%08lx", hr);
    if (!g_factory) return 1;
    IClassFactory* bad = nullptr;
    CHECK(gco(__uuidof(IUnknown), __uuidof(IClassFactory), (void**)&bad) == CLASS_E_CLASSNOTAVAILABLE,
          "CLSID inconnu refuse");

    // ---- COM aggregation
    {
        printf("\n== Agregation COM (comme audiodg)\n");
        Outer outer;
        IUnknown* inner = nullptr;
        hr = g_factory->CreateInstance(&outer, __uuidof(IUnknown), (void**)&inner);
        CHECK(SUCCEEDED(hr) && inner, "CreateInstance(outer, IID_IUnknown) hr=0x%08lx", hr);
        IAudioProcessingObject* a = nullptr;
        if (inner) {
            outer.inner = inner;
            LONG before = outer.ref;
            hr = inner->QueryInterface(__uuidof(IAudioProcessingObject), (void**)&a);
            CHECK(SUCCEEDED(hr) && outer.ref == before + 1, "QI interne -> AddRef delegue a l'objet externe");
            IUnknown* viaApo = nullptr;
            a->QueryInterface(__uuidof(IUnknown), (void**)&viaApo);
            CHECK(viaApo == &outer, "IAudioProcessingObject::QI(IUnknown) renvoie l'externe");
            if (viaApo) viaApo->Release();
            a->Release();
            IAudioSystemEffects2* fx = nullptr;
            CHECK(SUCCEEDED(inner->QueryInterface(__uuidof(IAudioSystemEffects2), (void**)&fx)), "IAudioSystemEffects2");
            if (fx) {
                GUID* list = nullptr;
                UINT cnt = 0;
                fx->GetEffectsList(&list, &cnt, nullptr);
                CHECK(cnt == 1 && list && list[0] == AUDIO_EFFECT_TYPE_NOISE_SUPPRESSION,
                      "GetEffectsList = { NOISE_SUPPRESSION }");
                CoTaskMemFree(list);
                fx->Release();
            }
            inner->Release();
        }
    }

    // ---- registration properties
    {
        printf("\n== Proprietes d'enregistrement\n");
        IAudioProcessingObject* a = nullptr;
        g_factory->CreateInstance(nullptr, __uuidof(IAudioProcessingObject), (void**)&a);
        APO_REG_PROPERTIES* rp = nullptr;
        hr = a ? a->GetRegistrationProperties(&rp) : E_FAIL;
        CHECK(SUCCEEDED(hr) && rp && rp->clsid == __uuidof(RxVoiceApo), "GetRegistrationProperties: CLSID");
        if (rp) {
            CHECK(rp->Flags == (APO_FLAG_DEFAULT | APO_FLAG_INPLACE), "Flags = 0x%x (DEFAULT|INPLACE)", rp->Flags);
            CHECK(rp->u32MinInputConnections == 1 && rp->u32MaxInputConnections == 1 &&
                      rp->u32MinOutputConnections == 1 && rp->u32MaxOutputConnections == 1,
                  "connexions 1/1/1/1");
            CoTaskMemFree(rp);
        }
        WAVEFORMATEXTENSIBLE w16 = FloatFormat(1, 48000, true);
        IAudioMediaType *mt16 = nullptr, *sup = nullptr;
        CreateAudioMediaType(&w16.Format, sizeof(w16), &mt16);
        hr = a->IsInputFormatSupported(nullptr, mt16, &sup);
        UNCOMPRESSEDAUDIOFORMAT uf = {};
        if (sup) sup->GetUncompressedAudioFormat(&uf);
        CHECK(hr != S_OK && sup && uf.guidFormatType == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
              "PCM16 refuse, float32 propose (hr=0x%08lx)", hr);
        if (sup) sup->Release();
        if (mt16) mt16->Release();
        if (a) a->Release();
    }

    if (argc >= 8 && !wcscmp(argv[6], L"--check-reg")) CheckReg(argv[7]);

    // ---- audio
    std::vector<float> x, ref;
    int ch = 0, rate = 0, rch = 0, rrate = 0;
    if (!ReadWav(argv[2], x, ch, rate) || !ReadWav(argv[3], ref, rch, rrate) || ch != 1 || rch != 1) {
        printf("[FAIL] lecture WAV (mono attendu)\n");
        return 1;
    }
    printf("\n== Audio : %ls (%.1f s, %d Hz) vs reference rxvoice-cli\n", argv[2], x.size() / (double)rate, rate);

    struct Case {
        const char* name;
        int ch;
        bool inplace;
        std::vector<UINT32> pattern;
        UINT32 maxF;
    } cases[] = {
        {"mono, 480 trames, en place", 1, true, {480}, 480},
        {"stereo, 480 trames, tampons separes", 2, false, {480}, 480},
        {"mono, tailles irregulieres (441/512/7/960/100/480)", 1, false, {441, 512, 7, 960, 100, 480}, 960},
    };
    for (auto& cs : cases) {
        printf("\n-- %s\n", cs.name);
        Host h;
        DWORD t0 = GetTickCount();
        bool ok = h.Open(cs.ch, rate, cs.maxF, cs.inplace);
        CHECK(ok, "Initialize + IsInputFormatSupported + LockForProcess (%lu ms, chargement modele)",
              GetTickCount() - t0);
        if (!ok) {
            h.Close();
            continue;
        }
        bool mism = false;
        t0 = GetTickCount();
        std::vector<float> y = RunFile(h, x, cs.pattern, &mism);
        DWORD dt = GetTickCount() - t0;
        UINT32 lat = h.LatencySamples();
        printf("  traitement %.1f s d'audio en %lu ms, GetLatency = %u ech. (%.2f ms)\n", y.size() / (double)rate, dt,
               lat, lat * 1000.0 / rate);
        Cmp c = Compare(y, ref, (int)lat, 1000);
        bool exact = c.maxAbs == 0.0;
        CHECK(c.lag == (int)lat, "alignement optimal = %d ech. (GetLatency %u)", c.lag, lat);
        CHECK(c.errDb < -60.0, "ecart vs rxvoice-cli : %s max |d| = %.3g, erreur %.1f dB", exact ? "IDENTIQUE," : "",
              c.maxAbs, c.errDb);
        if (cs.ch > 1) CHECK(!mism, "tous les canaux identiques");
        bool finite = true;
        for (float v : y) finite &= isfinite(v) != 0;
        CHECK(finite, "pas de NaN/inf");
        std::vector<float> aligned(y.begin() + c.lag, y.begin() + std::min(y.size(), c.lag + x.size()));
        wchar_t fn[64];
        swprintf_s(fn, L"\\apo_case%d.wav", (int)(&cs - cases));
        WriteWav(outdir + fn, aligned, 1, rate);
        h.Close();
    }

    // ---- live control through shared memory + rxapo-ctl
    {
        printf("\n-- pilotage en direct (memoire partagee %ls + rxapo-ctl)\n", shmName);
        Host h;
        if (!h.Open(1, rate, 480, true)) {
            CHECK(false, "ouverture");
        } else {
            UINT32 lat = h.LatencySamples();
            std::vector<float> blk(480);
            size_t pos = 0;
            auto run = [&](size_t frames, std::vector<float>* y) {
                for (size_t k = 0; k < frames; k += 480, pos += 480) {
                    for (int i = 0; i < 480; i++) blk[i] = x[(pos + i) % x.size()];
                    h.Process(blk.data(), blk.data(), 480);
                    if (y) y->insert(y->end(), blk.begin(), blk.end());
                }
            };
            run(48000, nullptr);
            std::string out;
            int code = RunCtl(ctl, L"status --json", &out);
            CHECK(code == 0 && out.find("\"running\":true") != std::string::npos &&
                      out.find("\"rx_ok\":true") != std::string::npos,
                  "rxapo-ctl status --json : running + rx_ok (code %d)", code);
            printf("         %s", out.substr(0, 400).c_str());
            if (out.size() > 400) printf("...\n");

            code = RunCtl(ctl, L"disable", &out);
            CHECK(code == 0 && out.find("direct") != std::string::npos, "rxapo-ctl disable -> %s", out.c_str());
            size_t start = pos;
            std::vector<float> y;
            run(96000, &y); // 2 s
            // after crossfade, bypass output = input delayed by the same latency
            double e = 0, s = 0;
            for (size_t i = 24000; i < y.size(); i++) {
                double d = y[i] - x[(start + i - lat) % x.size()];
                e += d * d;
                s += (double)x[(start + i - lat) % x.size()] * x[(start + i - lat) % x.size()];
            }
            double bdb = 10 * log10((e + 1e-30) / (s + 1e-30));
            CHECK(bdb < -60.0, "bypass = entree retardee de %u ech. (latence constante), erreur %.1f dB", lat, bdb);
            code = RunCtl(ctl, L"status --json", &out);
            CHECK(out.find("\"bypassed\":true") != std::string::npos && out.find("\"enabled\":0") != std::string::npos,
                  "status : bypassed + enabled 0");

            code = RunCtl(ctl, L"enable", &out);
            run(48000, nullptr);
            code = RunCtl(ctl, L"set-preset fort", &out);
            CHECK(code == 0, "rxapo-ctl set-preset fort");
            code = RunCtl(ctl, L"set ns_atten_lim_db=30 output_gain_db=-3", &out);
            CHECK(code == 0, "rxapo-ctl set ns_atten_lim_db=30 output_gain_db=-3");
            code = RunCtl(ctl, L"set bogus=1", &out);
            CHECK(code != 0, "parametre inconnu refuse");
            code = RunCtl(ctl, L"set ns_atten_lim_db=1000", &out);
            CHECK(code != 0, "valeur hors plage refusee");
            run(4800, nullptr);
            code = RunCtl(ctl, L"status --json", &out);
            CHECK(out.find("\"preset\":\"fort\"") != std::string::npos &&
                      out.find("\"ns_atten_lim_db\":30") != std::string::npos &&
                      out.find("\"bypassed\":false") != std::string::npos,
                  "status reflete preset fort + surcharges, actif");
            std::wstring sf = dataDir + L"\\settings.txt";
            RxApoSettings fs;
            bool loaded = rxapo_load_settings_file(&fs);
            CHECK(loaded && fs.preset == 2 && fs.override_count == 2 && fs.enabled == 1,
                  "settings.txt persiste (preset 2, 2 surcharges)");
            code = RunCtl(ctl, L"unset output_gain_db", &out);
            run(4800, nullptr);
            RxApoSettings live = {};
            RxApoMapping m;
            bool open = rxapo_map_open(&m);
            if (open) rxapo_seq_read(&m.view->settings_seq, &m.view->settings, &live, sizeof(live), nullptr);
            CHECK(open && live.override_count == 1 && live.overrides[0].id == RXV_P_NS_ATTEN_LIM_DB,
                  "unset : 1 surcharge restante");
            RxApoStatus st = {};
            if (open) rxapo_seq_read(&m.view->status_seq, &m.view->status, &st, sizeof(st), nullptr);
            CHECK(open && st.applied_settings_seq == m.view->settings_seq, "APO a applique la derniere version (seq %lld)",
                  (long long)st.applied_settings_seq);
            CHECK(open && m.view->instances_locked == 1, "instances_locked = %ld", open ? m.view->instances_locked : -1);
            RunCtl(ctl, L"reset", &out);
            RunCtl(ctl, L"set-preset normal", &out);

            // silent buffers carrying garbage must not leak into the output
            std::vector<float> junk(480, 0.9f);
            double peak = 0;
            for (int k = 0; k < 300; k++) {
                h.Process(junk.data(), blk.data(), 480, true);
                if (k >= 20) // skip the latency tail of the previous speech
                    for (float v : blk) peak = std::max(peak, (double)fabs(v));
            }
            CHECK(peak < 0.05, "tampons BUFFER_SILENT (contenu 0.9) traites comme silence : crete sortie %.5f", peak);
            h.Close();
            if (open) {
                CHECK(m.view->instances_locked == 0, "UnlockForProcess -> instances_locked = 0");
                rxapo_map_close(&m);
            }
        }
        std::string out;
        int code = RunCtl(ctl, L"params", &out);
        CHECK(code == 0 && out.find("ns_atten_lim_db") != std::string::npos, "rxapo-ctl params");
    }

    printf("\n%s (%d echec(s))\n", g_fail ? "ECHEC" : "TOUS LES TESTS OK", g_fail);
    return g_fail ? 1 : 0;
}
