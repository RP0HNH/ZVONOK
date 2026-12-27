#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <mmdeviceapi.h>
#include <audioclient.h>
#include <audioclientactivationparams.h>
#include <wrl.h>

using namespace Microsoft::WRL;

// The callback can outlive the waiting thread after timeout. Keep the event,
// property backing storage and client on the reference-counted callback.
class Activation final : public RuntimeClass<RuntimeClassFlags<ClassicCom>,
        IActivateAudioInterfaceCompletionHandler, FtmBase> {
public:
    HANDLE done = CreateEventW(nullptr, TRUE, FALSE, nullptr);
    HRESULT result = E_PENDING;
    ComPtr<IAudioClient> client;
    AUDIOCLIENT_ACTIVATION_PARAMS params{};
    PROPVARIANT value{};
    ~Activation() { if (done) CloseHandle(done); }

    STDMETHODIMP ActivateCompleted(IActivateAudioInterfaceAsyncOperation* operation) override {
        ComPtr<IUnknown> obj;
        HRESULT status = E_FAIL;
        result = operation->GetActivateResult(&status, &obj);
        if (SUCCEEDED(result)) result = status;
        if (SUCCEEDED(result)) result = obj ? obj.As(&client) : E_POINTER;
        SetEvent(done);
        return S_OK;
    }
};

extern "C" HRESULT zv_loopback(IAudioClient** out) {
    auto cb = Make<Activation>();
    if (!cb || !cb->done) return E_OUTOFMEMORY;
    cb->params.ActivationType = AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK;
    cb->params.ProcessLoopbackParams.TargetProcessId = GetCurrentProcessId();
    cb->params.ProcessLoopbackParams.ProcessLoopbackMode =
        PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE;
    cb->value.vt = VT_BLOB;
    cb->value.blob.cbSize = sizeof(cb->params);
    cb->value.blob.pBlobData = reinterpret_cast<BYTE*>(&cb->params);
    ComPtr<IActivateAudioInterfaceAsyncOperation> operation;
    HRESULT hr = ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
        __uuidof(IAudioClient), &cb->value, cb.Get(), &operation);
    if (FAILED(hr)) return hr;
    if (WaitForSingleObject(cb->done, 5000) != WAIT_OBJECT_0)
        return HRESULT_FROM_WIN32(ERROR_TIMEOUT);
    if (FAILED(cb->result)) return cb->result;
    // Process loopback does not provide a physical device mix format.
    WAVEFORMATEX fmt{WAVE_FORMAT_PCM, 2, 48000, 192000, 4, 16, 0};
    hr = cb->client->Initialize(AUDCLNT_SHAREMODE_SHARED,
        AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK |
        AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, 0, 0, &fmt, nullptr);
    if (SUCCEEDED(hr)) *out = cb->client.Detach();
    return hr;
}
