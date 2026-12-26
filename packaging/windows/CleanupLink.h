#pragma once
#include "FinishInstall.h"
#include <exdisp.h>
#include <shldisp.h>
#include <shlguid.h>
#include <shlobj.h>
#include <winrt/base.h>

namespace cleanup_link {
// An elevated MSI client can belong to a different account. Ask the signed-in
// user's desktop Explorer to open the fixed URL. Never fall back to launching
// a handler in the custom-action host (including SYSTEM).
inline bool desktop_user() {
    DWORD pid = 0;
    if (!GetWindowThreadProcessId(GetShellWindow(), &pid)) return false;
    HANDLE shell = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid);
    if (!shell) return false;
    HANDLE token = nullptr;
    DWORD session = 0, size = 0;
    TOKEN_ELEVATION elevation{};
    const bool ok = OpenProcessToken(shell, TOKEN_QUERY, &token) &&
        finish_install::normal_token(token, session) &&
        GetTokenInformation(token, TokenElevation, &elevation, sizeof(elevation), &size) &&
        !elevation.TokenIsElevated;
    if (token) CloseHandle(token);
    CloseHandle(shell);
    return ok;
}

inline HRESULT open(const wchar_t* address) {
    if (!desktop_user()) return E_ACCESSDENIED;
    const HRESULT init = CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED);
    if (FAILED(init) && init != RPC_E_CHANGED_MODE) return init;
    struct Apartment { HRESULT status; ~Apartment() { if (SUCCEEDED(status)) CoUninitialize(); } } apartment{init};
    winrt::com_ptr<IShellWindows> windows;
    winrt::com_ptr<IDispatch> desktop, background, app;
    winrt::com_ptr<IServiceProvider> provider;
    winrt::com_ptr<IShellBrowser> browser;
    winrt::com_ptr<IShellView> view;
    winrt::com_ptr<IShellFolderViewDual> folder;
    winrt::com_ptr<IShellDispatch2> shell;
    VARIANT location{}, empty{};
    location.vt = VT_I4;
    location.lVal = CSIDL_DESKTOP;
    long hwnd = 0;
    if (FAILED(CoCreateInstance(CLSID_ShellWindows, nullptr, CLSCTX_LOCAL_SERVER, IID_PPV_ARGS(windows.put()))) ||
        windows->FindWindowSW(&location, &empty, SWC_DESKTOP, &hwnd, SWFO_NEEDDISPATCH, desktop.put()) != S_OK ||
        !desktop || FAILED(desktop->QueryInterface(IID_PPV_ARGS(provider.put()))) ||
        FAILED(provider->QueryService(SID_STopLevelBrowser, IID_PPV_ARGS(browser.put()))) ||
        FAILED(browser->QueryActiveShellView(view.put())) ||
        FAILED(view->GetItemObject(SVGIO_BACKGROUND, IID_PPV_ARGS(background.put()))) || !background ||
        FAILED(background->QueryInterface(IID_PPV_ARGS(folder.put()))) ||
        FAILED(folder->get_Application(app.put())) || !app ||
        FAILED(app->QueryInterface(IID_PPV_ARGS(shell.put())))) return E_FAIL;
    BSTR url = SysAllocString(address);
    if (!url) return E_OUTOFMEMORY;
    const HRESULT result = shell->ShellExecute(url, empty, empty, empty, empty);
    SysFreeString(url);
    return result;
}
}
