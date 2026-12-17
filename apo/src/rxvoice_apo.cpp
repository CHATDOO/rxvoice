// rxvoice_apo.cpp - rxvoice capture APO + COM plumbing.
//
// Real-time path (APOProcess): no locks, no waits, no allocations in this
// file. rxv_process itself is lock-free; note that DeepFilterNet's tract
// backend performs small heap allocations per 10 ms frame (served by
// mimalloc's thread-local free lists inside rxvoice) - see README.
#include "rxvoice_apo.h"
#include <ksmedia.h>
#include <new>
#pragma warning(disable : 4815) // zero-sized IID array in CRegAPOProperties<1>

static volatile LONG g_objects = 0;
static volatile LONG g_serverLocks = 0;

// ---------------------------------------------------------------------------
// process-wide shared mapping (one per audiodg)

static RxApoMapping g_map;
static INIT_ONCE g_mapOnce = INIT_ONCE_STATIC_INIT;

static BOOL CALLBACK InitMapping(PINIT_ONCE, PVOID, PVOID*)
{
    if (rxapo_map_create(&g_map)) {
        RxApoShared* sh = g_map.view;
        InterlockedExchange(&sh->instances_alive, 0);
        InterlockedExchange(&sh->instances_locked, 0);
        sh->status.pid = GetCurrentProcessId();
    }
    return TRUE; // never fatal: the APO works without the mapping
}

static RxApoShared* SharedView()
{
    InitOnceExecuteOnce(&g_mapOnce, InitMapping, nullptr, nullptr);
    return g_map.view;
}

// ---------------------------------------------------------------------------
// registration properties

const CRegAPOProperties<1> CRxVoiceApo::s_RegProperties(
    __uuidof(RxVoiceApo), L"rxvoice APO", L"Copyright (c) 2026 rxvoice (MIT OR Apache-2.0)", 1, 0,
    __uuidof(IAudioProcessingObject),
    (APO_FLAG)(APO_FLAG_SAMPLESPERFRAME_MUST_MATCH | APO_FLAG_FRAMESPERSECOND_MUST_MATCH |
               APO_FLAG_BITSPERSAMPLE_MUST_MATCH | APO_FLAG_INPLACE),
    1, 1, 1, 1, ULONG_MAX);

CRxVoiceApo::CRxVoiceApo(IUnknown* outer)
    : CBaseAudioProcessingObject(s_RegProperties), m_ref(1)
{
    m_outer = outer ? outer : reinterpret_cast<IUnknown*>(static_cast<INonDelegatingUnknown*>(this));
    InterlockedIncrement(&g_objects);
    for (UINT32 i = 0; i < RXV_P_COUNT; i++) {
        float mn = 0, mx = 0, def = 0;
        m_defaults[i] = (rxv_param_range(i, &mn, &mx, &def) == 0) ? def : 0.0f;
    }
    LARGE_INTEGER f;
    QueryPerformanceFrequency(&f);
    m_qpcToSec = 1.0 / (double)f.QuadPart;
    rxapo_default_settings(&m_scratch);
    m_sh = SharedView();
    if (m_sh) InterlockedIncrement(&m_sh->instances_alive);
}

CRxVoiceApo::~CRxVoiceApo()
{
    if (m_rx) rxv_destroy(m_rx);
    if (m_dry) _aligned_free(m_dry);
    if (m_sh) InterlockedDecrement(&m_sh->instances_alive);
    InterlockedDecrement(&g_objects);
}

// ---------------------------------------------------------------------------
// IUnknown

STDMETHODIMP CRxVoiceApo::QueryInterface(REFIID riid, void** ppv) { return m_outer->QueryInterface(riid, ppv); }
STDMETHODIMP_(ULONG) CRxVoiceApo::AddRef() { return m_outer->AddRef(); }
STDMETHODIMP_(ULONG) CRxVoiceApo::Release() { return m_outer->Release(); }

HRESULT STDMETHODCALLTYPE CRxVoiceApo::NonDelegatingQueryInterface(REFIID riid, void** ppv)
{
    if (!ppv) return E_POINTER;
    *ppv = nullptr;
    if (riid == __uuidof(IUnknown)) {
        *ppv = static_cast<INonDelegatingUnknown*>(this);
        NonDelegatingAddRef();
        return S_OK;
    }
    if (riid == __uuidof(IAudioProcessingObject)) *ppv = static_cast<IAudioProcessingObject*>(this);
    else if (riid == __uuidof(IAudioProcessingObjectRT)) *ppv = static_cast<IAudioProcessingObjectRT*>(this);
    else if (riid == __uuidof(IAudioProcessingObjectConfiguration))
        *ppv = static_cast<IAudioProcessingObjectConfiguration*>(this);
    else if (riid == __uuidof(IAudioSystemEffects)) *ppv = static_cast<IAudioSystemEffects*>(this);
    else if (riid == __uuidof(IAudioSystemEffects2)) *ppv = static_cast<IAudioSystemEffects2*>(this);
    else return E_NOINTERFACE;
    reinterpret_cast<IUnknown*>(*ppv)->AddRef(); // goes to the outer object
    return S_OK;
}

ULONG STDMETHODCALLTYPE CRxVoiceApo::NonDelegatingAddRef() { return (ULONG)InterlockedIncrement(&m_ref); }

ULONG STDMETHODCALLTYPE CRxVoiceApo::NonDelegatingRelease()
{
    LONG r = InterlockedDecrement(&m_ref);
    if (r == 0) delete this;
    return (ULONG)r;
}

// ---------------------------------------------------------------------------
// IAudioProcessingObject

STDMETHODIMP CRxVoiceApo::Initialize(UINT32 cbDataSize, BYTE* pbyData)
{
    if (cbDataSize && !pbyData) return E_POINTER;
    if (pbyData && cbDataSize < sizeof(APOInitBaseStruct)) return E_INVALIDARG;
    EnterCriticalSection(&m_CritSec);
    if (pbyData) {
        const APOInitBaseStruct* base = reinterpret_cast<const APOInitBaseStruct*>(pbyData);
        if (base->cbSize != cbDataSize) {
            LeaveCriticalSection(&m_CritSec);
            return E_INVALIDARG;
        }
        if (cbDataSize >= sizeof(APOInitSystemEffects2)) {
            const APOInitSystemEffects2* init2 = reinterpret_cast<const APOInitSystemEffects2*>(pbyData);
            // Windows sometimes instantiates APOs only to list effects: do not
            // load the 30 MB model then.
            m_discoveryOnly = init2->InitializeForDiscoveryOnly != FALSE;
        }
    }
    m_bIsInitialized = true;
    LeaveCriticalSection(&m_CritSec);
    return S_OK;
}

STDMETHODIMP CRxVoiceApo::GetLatency(HNSTIME* pTime)
{
    if (!pTime) return E_POINTER;
    *pTime = 0;
    if (m_rx && m_rxPrepared && !m_passthrough) {
        UINT32 samples = rxv_get_latency_samples(m_rx);
        UINT32 rate = m_rate ? m_rate : 48000;
        *pTime = (HNSTIME)((double)samples * 1e7 / (double)rate + 0.5);
    }
    return S_OK;
}

STDMETHODIMP CRxVoiceApo::Reset()
{
    // rxvoice keeps its model/STFT state on purpose (never reset); nothing to do.
    return S_OK;
}

// ---------------------------------------------------------------------------
// IAudioProcessingObjectConfiguration

STDMETHODIMP CRxVoiceApo::LockForProcess(UINT32 nIn, APO_CONNECTION_DESCRIPTOR** ppIn, UINT32 nOut,
                                         APO_CONNECTION_DESCRIPTOR** ppOut)
{
    if (!ppIn || !ppOut || nIn != 1 || nOut != 1 || !ppIn[0] || !ppOut[0]) return APOERR_NUM_CONNECTIONS_INVALID;
    EnterCriticalSection(&m_CritSec);
    HRESULT hr = CBaseAudioProcessingObject::LockForProcess(nIn, ppIn, nOut, ppOut);
    if (FAILED(hr)) {
        LeaveCriticalSection(&m_CritSec);
        return hr;
    }
    UNCOMPRESSEDAUDIOFORMAT fmt;
    hr = ppIn[0]->pFormat->GetUncompressedAudioFormat(&fmt);
    if (FAILED(hr) || fmt.guidFormatType != KSDATAFORMAT_SUBTYPE_IEEE_FLOAT || fmt.dwBytesPerSampleContainer != 4 ||
        fmt.dwSamplesPerFrame == 0 || fmt.dwSamplesPerFrame > 32) {
        CBaseAudioProcessingObject::UnlockForProcess();
        LeaveCriticalSection(&m_CritSec);
        return APOERR_FORMAT_NOT_SUPPORTED;
    }
    m_channels = fmt.dwSamplesPerFrame;
    m_rate = (UINT32)(fmt.fFramesPerSecond + 0.5f);
    m_maxFrames = ppIn[0]->u32MaxFrameCount;
    if (m_dry) _aligned_free(m_dry);
    m_dry = (float*)_aligned_malloc((size_t)m_maxFrames * m_channels * sizeof(float) + 64, 64);
    m_passthrough = (m_dry == nullptr);
    m_consecutiveErrors = 0;

    if (!m_passthrough) {
        if (!m_rx) m_rx = rxv_create(); // ~0.3 s model load, not on the RT thread
        m_rxPrepared = m_rx && rxv_prepare(m_rx, m_rate) == 0;
        if (!m_rxPrepared) m_passthrough = true;
    }
    if (m_sh) {
        InterlockedIncrement(&m_sh->instances_locked);
        InterlockedExchange64(&m_sh->lock_tick_ms, (LONG64)GetTickCount64());
    }
    m_appliedSeq = -1;
    PollSettings(true);
    LeaveCriticalSection(&m_CritSec);
    return S_OK;
}

STDMETHODIMP CRxVoiceApo::UnlockForProcess()
{
    EnterCriticalSection(&m_CritSec);
    HRESULT hr = CBaseAudioProcessingObject::UnlockForProcess();
    if (SUCCEEDED(hr) && m_sh) InterlockedDecrement(&m_sh->instances_locked);
    // keep m_rx (model) alive: re-locking must not reload it
    LeaveCriticalSection(&m_CritSec);
    return hr;
}

// ---------------------------------------------------------------------------
// settings / status

void CRxVoiceApo::ApplySettings(const RxApoSettings& s)
{
    if (m_rx) {
        // back to library defaults so removed overrides really disappear, then
        // preset, then overrides; all atomics, read by the next rxv_process.
        for (UINT32 i = 0; i < RXV_P_COUNT; i++) rxv_set_param(m_rx, i, m_defaults[i]);
        rxv_set_preset(m_rx, s.preset <= 2 ? s.preset : RXV_PRESET_NORMAL);
        UINT32 n = s.override_count <= RXAPO_MAX_OVERRIDES ? s.override_count : RXAPO_MAX_OVERRIDES;
        for (UINT32 i = 0; i < n; i++) rxv_set_param(m_rx, s.overrides[i].id, s.overrides[i].value);
        rxv_set_param(m_rx, RXV_P_BYPASS, s.enabled ? 0.0f : 1.0f);
    }
    UINT32 en = s.enabled ? 1 : 0;
    if (en != m_enabled) {
        m_enabled = en;
        if (m_effectsEvent) SetEvent(m_effectsEvent); // non-blocking
    }
}

void CRxVoiceApo::PollSettings(bool force)
{
    if (!m_sh) {
        if (force) {
            rxapo_default_settings(&m_scratch);
            ApplySettings(m_scratch);
        }
        return;
    }
    LONG64 seq = m_sh->settings_seq;
    if (!force && seq == m_appliedSeq) return;
    LONG64 seen;
    if (force) {
        if (!rxapo_seq_read(&m_sh->settings_seq, &m_sh->settings, &m_scratch, sizeof(m_scratch), &seen, 100))
            return; // keep previous values, retry on next call
    } else if (!rxapo_seq_try_read(&m_sh->settings_seq, &m_sh->settings, &m_scratch, sizeof(m_scratch), &seen)) {
        return;
    }
    ApplySettings(m_scratch);
    m_appliedSeq = seen;
}

void CRxVoiceApo::PublishStatus(UINT32 frames, float cpuPct)
{
    RxApoShared* sh = m_sh;
    if (!sh) return;
    InterlockedExchange64(&sh->heartbeat_tick_ms, (LONG64)GetTickCount64());
    InterlockedIncrement64(&sh->heartbeat_count);
    LONG64 tok;
    if (!rxapo_seq_try_begin(&sh->status_seq, &tok)) return; // another instance is writing: skip
    RxApoStatus* st = &sh->status;
    st->pid = GetCurrentProcessId();
    UINT32 state = RXAPO_STATE_LOCKED;
    if (m_rx && m_rxPrepared) state |= RXAPO_STATE_RX_OK;
    if (m_passthrough) state |= RXAPO_STATE_PASSTHROUGH;
    if (!m_enabled) state |= RXAPO_STATE_BYPASSED;
    st->state = state;
    st->sample_rate = m_rate;
    st->channels = m_channels;
    st->max_frames = m_maxFrames;
    st->last_frames = frames;
    st->latency_samples = (m_rx && m_rxPrepared && !m_passthrough) ? rxv_get_latency_samples(m_rx) : 0;
    st->process_calls = m_calls;
    st->error_count = m_errors;
    st->cpu_pct = cpuPct;
    st->cpu_peak_pct = m_cpuPeak;
    st->applied_settings_seq = m_appliedSeq;
    if (m_rx && m_rxPrepared) rxv_get_meters(m_rx, &st->meters);
    rxapo_seq_end(&sh->status_seq, tok);
}

// ---------------------------------------------------------------------------
// IAudioProcessingObjectRT

#pragma AVRT_CODE_BEGIN
STDMETHODIMP_(void) CRxVoiceApo::APOProcess(UINT32 nIn, APO_CONNECTION_PROPERTY** ppIn, UINT32 nOut,
                                            APO_CONNECTION_PROPERTY** ppOut)
{
    if (nIn < 1 || nOut < 1) return;
    APO_CONNECTION_PROPERTY* in = ppIn[0];
    APO_CONNECTION_PROPERTY* out = ppOut[0];
    UINT32 frames = in->u32ValidFrameCount;
    if (frames > m_maxFrames) frames = m_maxFrames;
    float* src = reinterpret_cast<float*>(in->pBuffer);
    float* dst = reinterpret_cast<float*>(out->pBuffer);
    const size_t n = (size_t)frames * m_channels;
    m_calls++;

    PollSettings(false);

    const bool silent = in->u32BufferFlags == BUFFER_SILENT;
    float cpuPct = m_cpu;
    if (!m_bIsLocked || m_passthrough || !m_rx || frames == 0) {
        if (silent) memset(dst, 0, n * sizeof(float));
        else if (dst != src) memcpy(dst, src, n * sizeof(float));
        out->u32BufferFlags = silent ? BUFFER_SILENT : BUFFER_VALID;
    } else {
        // Silent input buffers may hold garbage: feed real zeros so the
        // latency tail keeps flowing out.
        const float* x = src;
        if (silent) {
            memset(m_dry, 0, n * sizeof(float));
            x = m_dry;
        } else {
            memcpy(m_dry, src, n * sizeof(float));
        }
        LARGE_INTEGER t0, t1;
        QueryPerformanceCounter(&t0);
        int32_t r = rxv_process(m_rx, x, dst, frames, m_channels, m_rate);
        QueryPerformanceCounter(&t1);
        if (r != 0) {
            // rxvoice zeroed the output: hand the dry signal through instead
            memcpy(dst, m_dry, n * sizeof(float));
            m_errors++;
            if (++m_consecutiveErrors >= 50) m_passthrough = true; // 0.5 s of failures: give up until next Lock
        } else {
            m_consecutiveErrors = 0;
        }
        float pct = (float)((double)(t1.QuadPart - t0.QuadPart) * m_qpcToSec * 100.0 * m_rate / frames);
        m_cpu += 0.05f * (pct - m_cpu);
        m_cpuPeak = pct > m_cpuPeak ? pct : m_cpuPeak * 0.995f;
        cpuPct = m_cpu;
        out->u32BufferFlags = BUFFER_VALID;
    }
    out->u32ValidFrameCount = frames;
    PublishStatus(frames, cpuPct);
}
#pragma AVRT_CODE_END

// ---------------------------------------------------------------------------
// IAudioSystemEffects2

STDMETHODIMP CRxVoiceApo::GetEffectsList(LPGUID* ppEffectsIds, UINT* pcEffects, HANDLE Event)
{
    if (!ppEffectsIds || !pcEffects) return E_POINTER;
    *ppEffectsIds = nullptr;
    *pcEffects = 0;
    m_effectsEvent = Event;
    if (!m_enabled) return S_OK;
    GUID* list = (GUID*)CoTaskMemAlloc(sizeof(GUID));
    if (!list) return E_OUTOFMEMORY;
    list[0] = AUDIO_EFFECT_TYPE_NOISE_SUPPRESSION; // lets apps skip their own NS
    *ppEffectsIds = list;
    *pcEffects = 1;
    return S_OK;
}

// ---------------------------------------------------------------------------
// class factory + DLL exports

class CRxClassFactory final : public IClassFactory {
public:
    STDMETHOD(QueryInterface)(REFIID riid, void** ppv) override
    {
        if (!ppv) return E_POINTER;
        if (riid == __uuidof(IUnknown) || riid == __uuidof(IClassFactory)) {
            *ppv = static_cast<IClassFactory*>(this);
            AddRef();
            return S_OK;
        }
        *ppv = nullptr;
        return E_NOINTERFACE;
    }
    STDMETHOD_(ULONG, AddRef)() override { return 2; } // static singleton
    STDMETHOD_(ULONG, Release)() override { return 1; }
    STDMETHOD(CreateInstance)(IUnknown* outer, REFIID riid, void** ppv) override
    {
        if (!ppv) return E_POINTER;
        *ppv = nullptr;
        if (outer && riid != __uuidof(IUnknown)) return CLASS_E_NOAGGREGATION;
        CRxVoiceApo* apo = new (std::nothrow) CRxVoiceApo(outer);
        if (!apo) return E_OUTOFMEMORY;
        HRESULT hr = apo->NonDelegatingQueryInterface(riid, ppv);
        apo->NonDelegatingRelease(); // drop the construction reference
        return hr;
    }
    STDMETHOD(LockServer)(BOOL lock) override
    {
        if (lock) InterlockedIncrement(&g_serverLocks);
        else InterlockedDecrement(&g_serverLocks);
        return S_OK;
    }
};

static CRxClassFactory g_factory;

extern "C" HRESULT STDAPICALLTYPE DllGetClassObject(REFCLSID rclsid, REFIID riid, void** ppv)
{
    if (!ppv) return E_POINTER;
    *ppv = nullptr;
    if (rclsid != __uuidof(RxVoiceApo)) return CLASS_E_CLASSNOTAVAILABLE;
    return g_factory.QueryInterface(riid, ppv);
}

extern "C" HRESULT STDAPICALLTYPE DllCanUnloadNow()
{
    // Never unload: the Rust runtime (thread-locals, mimalloc) inside rxvoice
    // is not designed to be unmapped from a live process.
    return S_FALSE;
}

// Test/diagnostic helper: registration properties exactly as compiled in.
extern "C" const APO_REG_PROPERTIES* STDAPICALLTYPE rxapo_reg_properties()
{
    return &CRxVoiceApo::s_RegProperties.m_Properties;
}

BOOL WINAPI DllMain(HINSTANCE, DWORD, LPVOID) { return TRUE; }
