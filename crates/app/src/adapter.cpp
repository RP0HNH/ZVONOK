// Optional, session-scoped Wintun adapter. No shell, routing commands or system
// service. The elevated worker accepts only length-delimited filtered packets.
#define WIN32_LEAN_AND_MEAN
#include <winsock2.h>
#include <ws2tcpip.h>
#include <windows.h>
#include <iphlpapi.h>
#include <shellapi.h>
#include <cstring>
#include <string>

extern "C" bool zv_allowed(const BYTE*, size_t, const BYTE*, bool);
extern "C" DWORD zv_subnet_free(const BYTE* ip) {
    MIB_IPFORWARD_TABLE2* table = nullptr;
    auto err = GetIpForwardTable2(AF_INET, &table);
    if (err) return err;
    for (ULONG i=0; i<table->NumEntries; ++i) {
        const auto& dst=table->Table[i].DestinationPrefix;
        const auto len=dst.PrefixLength;
        if (!len) continue; // default route
        const auto mask=0xffffffffu << (32 - (len>24?24:len));
        ULONG candidate;
        memcpy(&candidate,ip,4);
        if ((ntohl(candidate ^ dst.Prefix.Ipv4.sin_addr.S_un.S_addr)&mask)==0) {
            err=ERROR_ADDRESS_ALREADY_ASSOCIATED;
            break;
        }
    }
    FreeMibTable(table);
    return err;
}

extern "C" DWORD zv_launch(const wchar_t* args, DWORD* pid) {
    wchar_t path[32768];
    if (!GetModuleFileNameW(nullptr,path,32768)) return GetLastError();
    SHELLEXECUTEINFOW info{};
    info.cbSize=sizeof(info);
    info.fMask=SEE_MASK_NOCLOSEPROCESS|SEE_MASK_NOASYNC;
    info.lpVerb=L"runas";
    info.lpFile=path;
    info.lpParameters=args;
    info.nShow=SW_HIDE;
    if(!ShellExecuteExW(&info)) return GetLastError();
    *pid=GetProcessId(info.hProcess);
    CloseHandle(info.hProcess);
    return *pid?0:ERROR_INVALID_HANDLE;
}

extern "C" bool zv_verify_client(HANDLE pipe,DWORD pid) {
    ULONG actual=0;
    return GetNamedPipeClientProcessId(pipe,&actual) && actual==pid;
}

struct Pipe {
    HANDLE value=INVALID_HANDLE_VALUE;
    ~Pipe(){ if(value!=INVALID_HANDLE_VALUE) CloseHandle(value); }
    bool open(const wchar_t* name) {
        value=CreateFileW(name,GENERIC_READ|GENERIC_WRITE,0,nullptr,OPEN_EXISTING,
            SECURITY_SQOS_PRESENT|SECURITY_IDENTIFICATION,nullptr);
        DWORD pid;
        if(value==INVALID_HANDLE_VALUE || !GetNamedPipeServerProcessId(value,&pid)) return false;
        HANDLE proc=OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION,FALSE,pid);
        if (!proc) return false;
        wchar_t self[32768],other[32768];
        DWORD size=32768;
        bool ok=GetModuleFileNameW(nullptr,self,32768) &&
            QueryFullProcessImageNameW(proc,0,other,&size) && !_wcsicmp(self,other);
        CloseHandle(proc);
        return ok;
    }
    bool write(const void* buf,DWORD n) {
        DWORD done;
        return WriteFile(value,buf,n,&done,nullptr) && done==n;
    }
};

struct Session {
    HANDLE adapter=nullptr, session=nullptr;
    void (WINAPI *close)(HANDLE)=nullptr;
    void (WINAPI *end)(HANDLE)=nullptr;
    ~Session() {
        if(session) end(session);
        if(adapter) close(adapter); // only the adapter created below
    }
};

static DWORD run(Pipe& pipe,const wchar_t* path,const BYTE* ip,bool test) {
    if(auto err=zv_subnet_free(ip)) return err;
    HMODULE dll=LoadLibraryExW(path,nullptr,LOAD_LIBRARY_SEARCH_SYSTEM32|LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR);
    if(!dll) return GetLastError();
#define API(name,ret,...) auto name=reinterpret_cast<ret (WINAPI*)(__VA_ARGS__)>(GetProcAddress(dll,"Wintun" #name)); if(!name)return ERROR_PROC_NOT_FOUND
    API(CreateAdapter,HANDLE,LPCWSTR,LPCWSTR,const GUID*);
    API(OpenAdapter,HANDLE,LPCWSTR);
    API(CloseAdapter,void,HANDLE);
    API(GetAdapterLUID,void,HANDLE,NET_LUID*);
    API(GetRunningDriverVersion,DWORD);
    API(StartSession,HANDLE,HANDLE,DWORD);
    API(EndSession,void,HANDLE);
    API(GetReadWaitEvent,HANDLE,HANDLE);
    API(ReceivePacket,BYTE*,HANDLE,DWORD*);
    API(ReleaseReceivePacket,void,HANDLE,const BYTE*);
    API(AllocateSendPacket,BYTE*,HANDLE,DWORD);
    API(SendPacket,void,HANDLE,const BYTE*);
#undef API
    Session tun;
    tun.close=CloseAdapter;
    tun.end=EndSession;
    const auto name=L"ZVONOK Virtual Network Adapter";
    if(HANDLE existing=OpenAdapter(name)){
        CloseAdapter(existing);
        return ERROR_ALREADY_EXISTS;
    }
    tun.adapter=CreateAdapter(name,L"ZVONOK",nullptr);
    if(!tun.adapter) return GetLastError();
    const auto version=GetRunningDriverVersion();
    if(!version) return ERROR_REVISION_MISMATCH;
    MIB_UNICASTIPADDRESS_ROW row;
    InitializeUnicastIpAddressEntry(&row);
    GetAdapterLUID(tun.adapter,&row.InterfaceLuid);
    row.Address.Ipv4.sin_family=AF_INET;
    memcpy(&row.Address.Ipv4.sin_addr,ip,4);
    row.OnLinkPrefixLength=24;
    row.DadState=IpDadStatePreferred;
    if(auto err=CreateUnicastIpAddressEntry(&row)) return err;
    tun.session=StartSession(tun.adapter,0x100000);
    if(!tun.session) return GetLastError();
    auto event=GetReadWaitEvent(tun.session);
    if(!event) return ERROR_INVALID_HANDLE;
    if(test) return 0;
    DWORD status[2]={0,version};
    if(!pipe.write(status,sizeof(status))) return ERROR_BROKEN_PIPE;
    BYTE buf[1502];
    for(;;){
        DWORD avail=0;
        if(!PeekNamedPipe(pipe.value,nullptr,0,nullptr,&avail,nullptr)) break;
        if(avail>=2) {
            WORD len=0;
            DWORD done;
            if(!ReadFile(pipe.value,&len,2,&done,nullptr)||done!=2||len<28||len>1500)break;
            if(!ReadFile(pipe.value,buf,len,&done,nullptr)||done!=len)break;
            if(zv_allowed(buf,len,ip,true)) {
                if(auto pkt=AllocateSendPacket(tun.session,len)){
                    memcpy(pkt,buf,len);
                    SendPacket(tun.session,pkt);
                }
            }
        }
        DWORD size=0;
        auto pkt=ReceivePacket(tun.session,&size);
        if(pkt) {
            bool valid=size<=1500 && zv_allowed(pkt,size,ip,false);
            if(valid) {
                memcpy(buf,&size,2);
                memcpy(buf+2,pkt,size);
            }
            ReleaseReceivePacket(tun.session,pkt);
            if(valid && !pipe.write(buf,size+2))break;
        }else if(GetLastError()!=ERROR_NO_MORE_ITEMS)break;
        else if(!avail)WaitForSingleObject(event,5);
    }
    return 0;
}

extern "C" DWORD zv_adapter(const wchar_t* path,const BYTE* ip,const wchar_t* channel) {
    Pipe pipe;
    if(channel && !pipe.open(channel)) return ERROR_ACCESS_DENIED;
    auto err=run(pipe,path,ip,!channel);
    if(err && channel) pipe.write(&err,sizeof(err));
    return err;
}
