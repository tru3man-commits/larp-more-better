#define NOMINMAX
#include <windows.h>
#include <dxgi1_4.h>
#include <d3d12.h>
#include <atomic>
#include <wrl/client.h>
#include "ffx_antilag2_dx12.h"
#include "flip.h"
namespace AL = AMD::AntiLag2DX12;
using Microsoft::WRL::ComPtr;
static AL::Context ctx{};
static std::atomic<bool> ready{false};
static std::atomic_flag starting = ATOMIC_FLAG_INIT;
extern "C" int amd_tick(ID3D12Device* d) {
    // Sole writer: simulation thread. Publish only after successful Update.
    if (starting.test_and_set()) return S_FALSE;
    struct Unlock { ~Unlock() { starting.clear(); } } unlock;
    if (!ctx.m_pAntiLagAPI) {
        HRESULT hr=AL::Initialize(&ctx,d);
        if(hr!=S_OK) return hr;
    }
    HRESULT hr=AL::Update(&ctx,true,0);
    ready.store(hr==S_OK);
    return hr;
}
extern "C" int amd_mark(int type) {
    if(!ready.load()) return S_FALSE;
    return type==2 ? AL::MarkEndOfFrameRendering(&ctx) : AL::SetFrameGenFrameType(&ctx,type==1);
}
struct Meter {
    ComPtr<IAmdExtFlipMeter> api;
    uint32_t flags=0;
    bool enabled=false;
    uint64_t prev=0;
    void off() {
        if(enabled){AmdExtFlipMeterConfig c{}; api->SetConfig(&c); enabled=false;}
    }
    ~Meter(){off();}
};
extern "C" void amd_free(Meter* m){delete m;}
extern "C" Meter* amd_new(ID3D12Device* d, IDXGISwapChain3* s) {
    auto dll=GetModuleHandleW(L"amdxc64.dll");
    if(!dll) return nullptr;
    auto create=reinterpret_cast<PFN_AmdExtD3DCreateInterface>(GetProcAddress(dll,"AmdExtD3DCreateInterface"));
    ComPtr<IAmdExtD3DFactory> factory;
    if(!create || FAILED(create(d,IID_PPV_ARGS(&factory))) || !factory) return nullptr;
    ComPtr<IAmdExtFlipMeter> api;
    if(FAILED(factory->CreateInterface(s,IID_PPV_ARGS(&api))) || !api) return nullptr;
    AmdExtFlipMeterCaps caps{}; caps.status=11;
    if(FAILED(api->GetCaps(0,&caps,sizeof(caps))) || caps.status || !caps.maxGeneratedFrames ||
       !(caps.supportedModes & 1) || (caps.supportedModes & 8)) return nullptr;
    auto m=new(std::nothrow) Meter;
    if(m){m->api=api; m->flags=((caps.supportedModes>>4)&6)|((caps.supportedModes>>7)&1);}
    return m;
}
static bool eligible(IDXGISwapChain3* s) {
    HWND h{}; RECT r{}; MONITORINFO mi{sizeof(mi)};
    if(FAILED(s->GetHwnd(&h)) || !h || IsIconic(h) || GetForegroundWindow()!=h || !GetClientRect(h,&r)) return false;
    MapWindowPoints(h,nullptr,reinterpret_cast<POINT*>(&r),2);
    return GetMonitorInfoW(MonitorFromWindow(h,MONITOR_DEFAULTTONEAREST),&mi) && EqualRect(&r,&mi.rcMonitor);
}
extern "C" int amd_flip(Meter* m, IDXGISwapChain3* s, ID3D12Resource* buffer,uint64_t id,uint32_t ns,int kind) {
    if(!m) return -1;
    if(kind<0 || !eligible(s)){m->off();return -2;}
    if(!m->enabled) {
        if(kind==0) return -3;
        AmdExtFlipMeterConfig c{}; c.mode=1; c.flags=m->flags; c.generatedFrames=1; c.status=11;
        HRESULT h=m->api->SetConfig(&c);
        if(FAILED(h)||c.status||c.mode!=1){auto code=c.status;c={};m->api->SetConfig(&c);return FAILED(h)?h:-100-int(code);}
        m->enabled=true;
    }
    LARGE_INTEGER now{},freq{}; QueryPerformanceFrequency(&freq); QueryPerformanceCounter(&now);
    AmdExtFlipMeterPresentInfo info{};
    info.presentId=id;info.framesLeft=kind;info.frameTimeNs=ns;
    info.targetQpc=now.QuadPart+uint64_t(ns)*freq.QuadPart/2000000000ULL;
    if(kind && id!=m->prev+1) info.flags=2;
    m->prev=id;
    uint32_t status=11;
    HRESULT h=m->api->Present(buffer,&info,&status);
    if(FAILED(h)){
        // Feedback reports the preceding flip. Keep the session through warmup.
        if(h==E_FAIL && status!=0) return int(status);
        m->off(); return h;
    }
    return int(status);
}
