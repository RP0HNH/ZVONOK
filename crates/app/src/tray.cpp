#define UNICODE
#define _UNICODE
#include <windows.h>
#include <commctrl.h>
#include <shellapi.h>

// All tray/menu state belongs to the event-loop thread.
static NOTIFYICONDATAW icon{};
static const UINT trayEvent = WM_APP + 431;
static UINT recreate, activate;
static int command;
static bool filePaste;
static int (*menuAction)(int);
extern "C" bool zv_file_paste() {
    bool pending=filePaste;
    filePaste=false;
    return pending;
}
static void restore() {
    ShowWindow(icon.hWnd, IsIconic(icon.hWnd) ? SW_RESTORE : SW_SHOW);
    SetForegroundWindow(icon.hWnd);
    InvalidateRect(icon.hWnd, nullptr, FALSE);
}
static LRESULT CALLBACK trayProc(HWND hwnd, UINT msg, WPARAM w, LPARAM l, UINT_PTR id, DWORD_PTR) {
    if (msg == WM_KEYDOWN && w == 'V' && GetFocus()==hwnd && (GetKeyState(VK_CONTROL)&0x8000) &&
        !(l & (1L<<30)) && (IsClipboardFormatAvailable(CF_HDROP)||IsClipboardFormatAvailable(CF_DIB))) {
        filePaste=true;
    }
    if (msg == WM_KILLFOCUS) filePaste=false;
    if (msg == WM_NCDESTROY) {
        Shell_NotifyIconW(NIM_DELETE,&icon);
        RemoveWindowSubclass(hwnd,trayProc,id);
    } else if (msg == recreate) {
        if (!Shell_NotifyIconW(NIM_ADD,&icon)) restore();
    } else if (msg == activate) {
        restore();
    } else if (msg == trayEvent && w == icon.uID) {
        if (l == WM_LBUTTONUP) restore();
        if (l == WM_RBUTTONUP) {
            POINT pt; GetCursorPos(&pt);
            int flags=menuAction(0);
            HMENU menu=CreatePopupMenu();
            AppendMenuW(menu,MF_STRING,1,L"Открыть ZVONOK");
            AppendMenuW(menu,MF_STRING,2,L"Настройки");
            AppendMenuW(menu,MF_SEPARATOR,0,nullptr);
            AppendMenuW(menu,MF_STRING,3,flags&1 ? L"Включить микрофон" : L"Выключить микрофон");
            if (flags&2) {
                AppendMenuW(menu,MF_STRING,4,flags&4 ? L"Включить звук" : L"Выключить звук");
                AppendMenuW(menu,MF_STRING,5,L"Выйти из созвона");
            }
            if (flags&8) AppendMenuW(menu,MF_STRING,6,L"Завершить сеанс экрана");
            AppendMenuW(menu,MF_SEPARATOR,0,nullptr);
            if (IsWindowVisible(hwnd)) AppendMenuW(menu,MF_STRING,7,L"Свернуть в трей");
            AppendMenuW(menu,MF_STRING,8,L"Выйти из ZVONOK");
            SetForegroundWindow(hwnd);
            int action=TrackPopupMenu(menu,TPM_RETURNCMD|TPM_RIGHTBUTTON,pt.x,pt.y,0,hwnd,nullptr);
            DestroyMenu(menu);
            PostMessageW(hwnd,WM_NULL,0,0);
            if(action==7) ShowWindow(hwnd,SW_HIDE);
            else if(action>=3 && action<=6) menuAction(action);
            else if(action) {
                command=action;
                if(action<=2 || action==8) restore();
                InvalidateRect(hwnd,nullptr,FALSE);
            }
        }
        return 0;
    }
    return DefSubclassProc(hwnd,msg,w,l);
}
extern "C" int zv_install(HWND hwnd, const wchar_t* name, int (*callback)(int)) {
    menuAction=callback;
    recreate=RegisterWindowMessageW(L"TaskbarCreated");
    activate=RegisterWindowMessageW(name);
    icon.cbSize=sizeof(icon); icon.hWnd=hwnd; icon.uID=1;
    icon.uFlags=NIF_ICON|NIF_TIP|NIF_MESSAGE; icon.uCallbackMessage=trayEvent;
    icon.hIcon=LoadIconW(GetModuleHandleW(nullptr),MAKEINTRESOURCEW(1));
    if(!icon.hIcon) icon.hIcon=LoadIconW(nullptr,IDI_APPLICATION);
    wcscpy_s(icon.szTip,L"ZVONOK");
    if (!SetWindowSubclass(hwnd,trayProc,1,0)) return 0;
    if (Shell_NotifyIconW(NIM_ADD,&icon)) return 1;
    RemoveWindowSubclass(hwnd,trayProc,1);
    return 0;
}
extern "C" void zv_activate(const wchar_t* name) {
    UINT msg=RegisterWindowMessageW(name);
    if(msg) PostMessageW(HWND_BROADCAST,msg,0,0);
}
extern "C" int zv_poll(int show) {
    if(show>0) restore();
    if(show<0) ShowWindow(icon.hWnd,SW_HIDE);
    int action=command; command=0; return action;
}
extern "C" int zv_startup(const wchar_t* value,int enable) {
    const auto key=L"Software\\Microsoft\\Windows\\CurrentVersion\\Run";
    if(enable<0) {
        wchar_t current[2048]={}; DWORD bytes=sizeof(current);
        return RegGetValueW(HKEY_CURRENT_USER,key,L"ZVONOK",RRF_RT_REG_SZ,nullptr,current,&bytes)==ERROR_SUCCESS && !wcscmp(current,value);
    }
    if(!enable) return RegDeleteKeyValueW(HKEY_CURRENT_USER,key,L"ZVONOK")==ERROR_SUCCESS;
    return RegSetKeyValueW(HKEY_CURRENT_USER,key,L"ZVONOK",REG_SZ,value,static_cast<DWORD>((wcslen(value)+1)*sizeof(wchar_t)))==ERROR_SUCCESS;
}
