// Runs inside explorer.exe and hides the Windows 11 taskbar background (XAML).
// The technique follows TranslucentTB (GPL-3.0). Clear only while fragwin holds the event.
#include <windows.h>
#include <unknwn.h>
#include <inspectable.h>
#include <ocidl.h>
#include <xamlom.h>
#undef GetCurrentTime
#include <winrt/Windows.Foundation.h>
#include <winrt/Windows.UI.Core.h>
#include <winrt/Windows.UI.Xaml.h>
#include <winrt/Windows.UI.Xaml.Media.h>
#include <winrt/Windows.UI.Xaml.Shapes.h>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

namespace wux = winrt::Windows::UI::Xaml;
using winrt::Windows::UI::Core::CoreDispatcher;
using winrt::Windows::UI::Core::CoreDispatcherPriority;

template <> inline bool winrt::is_guid_of<IVisualTreeServiceCallback2>(winrt::guid const& id) noexcept {
    return is_guid_of<IVisualTreeServiceCallback2, IVisualTreeServiceCallback>(id);
}

static const CLSID CLSID_FragTap = {0x6f1d3b52,0x8a4e,0x4c19,{0x9d,0x27,0x51,0xe0,0xb3,0x7a,0xc8,0x44}};
static HMODULE self;

struct Part { CoreDispatcher ui; winrt::weak_ref<wux::Shapes::Shape> shape; };
static std::mutex lock;
static std::vector<Part> parts;

static void Apply() {
    for (;;) {
        HANDLE e = OpenEventW(SYNCHRONIZE, FALSE, L"fragwin-clear");
        const double opacity = e ? 0.0 : 1.0;
        if (e) CloseHandle(e);
        std::vector<Part> copy;
        { std::lock_guard<std::mutex> g(lock); copy = parts; }
        for (auto const& p : copy) {
            try {
                p.ui.RunAsync(CoreDispatcherPriority::Normal, [weak = p.shape, opacity] {
                    if (auto s = weak.get()) s.Opacity(opacity);
                });
            } catch (...) {}
        }
        Sleep(500);
    }
}

static bool InTaskbar(wux::DependencyObject node) {
    while ((node = wux::Media::VisualTreeHelper::GetParent(node))) {
        auto f = node.try_as<wux::FrameworkElement>();
        if (f && f.Name() == L"TaskbarFrame") return true;
    }
    return false;
}

struct Watcher : winrt::implements<Watcher, IVisualTreeServiceCallback2, winrt::non_agile> {
    winrt::com_ptr<IXamlDiagnostics> diag;

    HRESULT STDMETHODCALLTYPE OnVisualTreeChange(ParentChildRelation, VisualElement el, VisualMutationType type) noexcept override {
        try {
            std::wstring name = el.Name ? el.Name : L"";
            if (type == Add && (name == L"BackgroundFill" || name == L"BackgroundStroke")) {
                winrt::Windows::Foundation::IInspectable obj;
                winrt::check_hresult(diag->GetIInspectableFromHandle(el.Handle, reinterpret_cast<::IInspectable**>(winrt::put_abi(obj))));
                auto shape = obj.try_as<wux::Shapes::Shape>();
                if (shape && InTaskbar(shape)) {
                    std::lock_guard<std::mutex> g(lock);
                    parts.push_back({shape.Dispatcher(), winrt::make_weak(shape)});
                }
            }
        } catch (...) {}
        SysFreeString(el.Name);
        SysFreeString(el.Type);
        SysFreeString(el.SrcInfo.FileName);
        SysFreeString(el.SrcInfo.Hash);
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE OnElementStateChanged(InstanceHandle, VisualElementState, LPCWSTR) noexcept override { return S_OK; }
};

struct Site : winrt::implements<Site, IObjectWithSite, winrt::non_agile> {
    winrt::com_ptr<IUnknown> site;

    HRESULT STDMETHODCALLTYPE SetSite(IUnknown* unknown) noexcept override {
        try {
            site.copy_from(unknown);
            if (!site) return S_OK;
            auto watcher = winrt::make_self<Watcher>();
            watcher->diag = site.as<IXamlDiagnostics>();
            auto service = site.as<IVisualTreeService3>();
            // A separate thread avoids hanging Explorer.
            std::thread([watcher, service] { service->AdviseVisualTreeChange(watcher.get()); }).detach();
            std::thread(Apply).detach();
            return S_OK;
        } catch (...) { return winrt::to_hresult(); }
    }
    HRESULT STDMETHODCALLTYPE GetSite(REFIID iid, void** out) noexcept override { return site.as(iid, out); }
};

struct Factory : winrt::implements<Factory, IClassFactory> {
    HRESULT STDMETHODCALLTYPE CreateInstance(IUnknown* outer, REFIID iid, void** out) noexcept override {
        if (outer) return CLASS_E_NOAGGREGATION;
        try { return winrt::make<Site>().as(iid, out); } catch (...) { return winrt::to_hresult(); }
    }
    HRESULT STDMETHODCALLTYPE LockServer(BOOL) noexcept override { return S_OK; }
};

#pragma comment(linker, "/export:DllGetClassObject,PRIVATE")
STDAPI DllGetClassObject(REFCLSID clsid, REFIID iid, LPVOID* out) {
    if (clsid != CLSID_FragTap) return CLASS_E_CLASSNOTAVAILABLE;
    try { return winrt::make<Factory>().as(iid, out); } catch (...) { return winrt::to_hresult(); }
}

static DWORD WINAPI Start(void*) {
    HMODULE xaml = LoadLibraryExW(L"Windows.UI.Xaml.dll", nullptr, LOAD_LIBRARY_SEARCH_SYSTEM32);
    if (!xaml) return 1;
    auto init = reinterpret_cast<decltype(&InitializeXamlDiagnosticsEx)>(GetProcAddress(xaml, "InitializeXamlDiagnosticsEx"));
    wchar_t path[MAX_PATH];
    if (!init || !GetModuleFileNameW(self, path, MAX_PATH)) return 1;
    for (int i = 1; i <= 60; i++) {
        std::wstring name = L"VisualDiagConnection" + std::to_wstring(i);
        if (SUCCEEDED(init(name.c_str(), GetCurrentProcessId(), nullptr, path, CLSID_FragTap, nullptr))) return 0;
        Sleep(500);
    }
    return 1;
}

// fragwin hooks Explorer's taskbar thread with this, which loads the DLL there.
extern "C" __declspec(dllexport) LRESULT CALLBACK FragHook(int code, WPARAM w, LPARAM l) {
    static bool started = false;
    if (!started) {
        started = true;
        HMODULE pinned;
        if (GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
                reinterpret_cast<LPCWSTR>(&FragHook), &pinned)) {
            self = pinned;
            if (HANDLE t = CreateThread(nullptr, 0, Start, nullptr, 0, nullptr)) CloseHandle(t);
        }
    }
    return CallNextHookEx(nullptr, code, w, l);
}
