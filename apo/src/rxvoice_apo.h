// rxvoice_apo.h - capture system-effect APO (MFX preferred, SFX fallback)
// wrapping the rxvoice voice-processing library.
#pragma once
#include <windows.h>
#include <unknwn.h>
#include <audioenginebaseapo.h>
#include <baseaudioprocessingobject.h>
#include "rxvoice.h"
#include "rxapo_shared.h"

// {9D47ECE5-1D24-4C2C-9B6C-A3AACB6FC62A}
class DECLSPEC_UUID("9D47ECE5-1D24-4C2C-9B6C-A3AACB6FC62A") RxVoiceApo;
#define RXAPO_CLSID_STR L"{9D47ECE5-1D24-4C2C-9B6C-A3AACB6FC62A}"

// Non-delegating IUnknown for COM aggregation (audiodg aggregates APOs).
struct INonDelegatingUnknown {
    virtual HRESULT STDMETHODCALLTYPE NonDelegatingQueryInterface(REFIID riid, void** ppv) = 0;
    virtual ULONG STDMETHODCALLTYPE NonDelegatingAddRef() = 0;
    virtual ULONG STDMETHODCALLTYPE NonDelegatingRelease() = 0;
};

class CRxVoiceApo final : public CBaseAudioProcessingObject, public IAudioSystemEffects2, public INonDelegatingUnknown {
public:
    explicit CRxVoiceApo(IUnknown* outer);
    ~CRxVoiceApo();

    // IUnknown (delegating)
    STDMETHOD(QueryInterface)(REFIID riid, void** ppv) override;
    STDMETHOD_(ULONG, AddRef)() override;
    STDMETHOD_(ULONG, Release)() override;
    // INonDelegatingUnknown
    HRESULT STDMETHODCALLTYPE NonDelegatingQueryInterface(REFIID riid, void** ppv) override;
    ULONG STDMETHODCALLTYPE NonDelegatingAddRef() override;
    ULONG STDMETHODCALLTYPE NonDelegatingRelease() override;

    // IAudioProcessingObject
    STDMETHOD(Initialize)(UINT32 cbDataSize, BYTE* pbyData) override;
    STDMETHOD(GetLatency)(HNSTIME* pTime) override;
    STDMETHOD(Reset)() override;
    // IAudioProcessingObjectConfiguration
    STDMETHOD(LockForProcess)(UINT32 u32NumInputConnections, APO_CONNECTION_DESCRIPTOR** ppInputConnections,
                              UINT32 u32NumOutputConnections, APO_CONNECTION_DESCRIPTOR** ppOutputConnections) override;
    STDMETHOD(UnlockForProcess)() override;
    // IAudioProcessingObjectRT
    STDMETHOD_(void, APOProcess)(UINT32 u32NumInputConnections, APO_CONNECTION_PROPERTY** ppInputConnections,
                                 UINT32 u32NumOutputConnections, APO_CONNECTION_PROPERTY** ppOutputConnections) override;
    // IAudioSystemEffects2
    STDMETHOD(GetEffectsList)(LPGUID* ppEffectsIds, UINT* pcEffects, HANDLE Event) override;

    static const CRegAPOProperties<1> s_RegProperties;

private:
    void PollSettings(bool force);              // RT-safe (one seqlock read attempt)
    void ApplySettings(const RxApoSettings& s); // RT-safe (rxvoice setters are atomics)
    void PublishStatus(UINT32 frames, float cpuPct);

    IUnknown* m_outer;
    volatile LONG m_ref;

    RxVoice* m_rx = nullptr;
    bool m_rxPrepared = false;
    bool m_passthrough = false; // rxvoice unusable -> dry copy
    UINT32 m_channels = 0;
    UINT32 m_rate = 0;
    UINT32 m_maxFrames = 0;
    float* m_dry = nullptr;     // copy of input for error fallback
    UINT32 m_consecutiveErrors = 0;
    UINT64 m_errors = 0;
    UINT64 m_calls = 0;

    RxApoShared* m_sh = nullptr;
    LONG64 m_appliedSeq = -1;
    RxApoSettings m_scratch;    // RT scratch (no stack bloat, no allocation)
    UINT32 m_enabled = 1;
    float m_defaults[RXV_P_COUNT];

    double m_qpcToSec = 0;
    float m_cpu = 0, m_cpuPeak = 0;
    HANDLE m_effectsEvent = nullptr;
    bool m_discoveryOnly = false;
};
