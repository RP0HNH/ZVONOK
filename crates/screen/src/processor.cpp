// GPU scaling and BGRA -> NV12. Resources belong to a single DXGI capture.
#include <d3d11.h>
#include <wrl/client.h>
#include <new>
using Microsoft::WRL::ComPtr;

struct Processor {
    ComPtr<ID3D11VideoDevice> device;
    ComPtr<ID3D11VideoContext> context;
    ComPtr<ID3D11VideoProcessorEnumerator> formats;
    ComPtr<ID3D11VideoProcessor> processor;
    ComPtr<ID3D11Texture2D> input, output, staging;
    ComPtr<ID3D11VideoProcessorInputView> inView;
    ComPtr<ID3D11VideoProcessorOutputView> outView;
    UINT width,height;
    bool init(ID3D11Device* d,ID3D11DeviceContext* c,UINT sw,UINT sh,UINT w,UINT h){
        width=w;height=h;
        if(FAILED(d->QueryInterface(IID_PPV_ARGS(&device))) || FAILED(c->QueryInterface(IID_PPV_ARGS(&context))))return false;
        D3D11_VIDEO_PROCESSOR_CONTENT_DESC desc{};
        desc.InputFrameFormat=D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE;
        desc.InputFrameRate=desc.OutputFrameRate={60,1};
        desc.InputWidth=sw;desc.InputHeight=sh;
        desc.OutputWidth=w;desc.OutputHeight=h;
        desc.Usage=D3D11_VIDEO_USAGE_OPTIMAL_SPEED;
        if(FAILED(device->CreateVideoProcessorEnumerator(&desc,&formats)) ||
           FAILED(device->CreateVideoProcessor(formats.Get(),0,&processor)))return false;
        D3D11_TEXTURE2D_DESC t{};
        t.Width=sw;t.Height=sh;t.ArraySize=t.MipLevels=1;t.SampleDesc.Count=1;
        t.Format=DXGI_FORMAT_B8G8R8A8_UNORM;t.BindFlags=D3D11_BIND_RENDER_TARGET;
        if(FAILED(d->CreateTexture2D(&t,nullptr,&input)))return false;
        D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC iv{};
        iv.ViewDimension=D3D11_VPIV_DIMENSION_TEXTURE2D;
        if(FAILED(device->CreateVideoProcessorInputView(input.Get(),formats.Get(),&iv,&inView)))return false;
        t.Width=w;t.Height=h;t.Format=DXGI_FORMAT_NV12;
        if(FAILED(d->CreateTexture2D(&t,nullptr,&output)))return false;
        D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC ov{};
        ov.ViewDimension=D3D11_VPOV_DIMENSION_TEXTURE2D;
        if(FAILED(device->CreateVideoProcessorOutputView(output.Get(),formats.Get(),&ov,&outView)))return false;
        context->VideoProcessorSetStreamAutoProcessingMode(processor.Get(),0,FALSE);
        context->VideoProcessorSetStreamFrameFormat(processor.Get(),0,D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
        t.Usage=D3D11_USAGE_STAGING;t.BindFlags=0;t.CPUAccessFlags=D3D11_CPU_ACCESS_READ;
        return SUCCEEDED(d->CreateTexture2D(&t,nullptr,&staging));
    }
};
extern "C" Processor* zv_create_processor(ID3D11Device* d,ID3D11DeviceContext* c,UINT sw,UINT sh,UINT w,UINT h){
    Processor* p=new(std::nothrow) Processor;
    if(p && p->init(d,c,sw,sh,w,h))return p;
    delete p;return nullptr;
}
extern "C" void zv_free_processor(Processor* p){delete p;}
extern "C" bool zv_process(Processor* p,ID3D11DeviceContext* c,ID3D11Texture2D* source,BYTE* bytes){
    c->CopyResource(p->input.Get(),source);
    D3D11_VIDEO_PROCESSOR_STREAM stream{};
    stream.Enable=TRUE;
    stream.pInputSurface=p->inView.Get();
    if(FAILED(p->context->VideoProcessorBlt(p->processor.Get(),p->outView.Get(),0,1,&stream)))return false;
    c->CopyResource(p->staging.Get(),p->output.Get());
    D3D11_MAPPED_SUBRESOURCE m{};
    if(FAILED(c->Map(p->staging.Get(),0,D3D11_MAP_READ,0,&m)))return false;
    bool ok=m.pData && m.RowPitch>=p->width;
    if(ok){
        for(UINT row=0;row<p->height*3/2;++row){
            memcpy(bytes+row*p->width,static_cast<BYTE*>(m.pData)+row*m.RowPitch,p->width);
        }
    }
    c->Unmap(p->staging.Get(),0);
    return ok;
}
