// SPDX-License-Identifier: MIT OR Apache-2.0
// Lightweight Windows non-clobbering .cadf launcher (pure Win32/COM, zero MFC).
// Usage: cadf_launcher.exe [--host autocad|bricscad] <file.cadf>

#include <windows.h>
#include <ole2.h>
#include <oleauto.h>
#include <shellapi.h>

#include <cwchar>
#include <fstream>
#include <string>
#include <vector>

namespace {

enum class HostKind {
    AutoCAD,
    BricsCAD,
};

bool has_control_chars(const std::wstring& s) {
    for (wchar_t c : s) {
        if (c < 0x20 || c == 0x7F) {
            return true;
        }
    }
    return false;
}

std::wstring escape_lisp_path(const std::wstring& raw) {
    std::wstring out;
    out.reserve(raw.size() + 16);
    for (wchar_t c : raw) {
        if (c == L'\n') {
            out += L"\\n";
        } else if (c == L'\r') {
            out += L"\\r";
        } else {
            if (c == L'\\' || c == L'"') {
                out.push_back(L'\\');
            }
            out.push_back(c);
        }
    }
    return out;
}

std::string wide_to_utf8(const std::wstring& input) {
    if (input.empty()) {
        return {};
    }
    int needed = WideCharToMultiByte(
        CP_UTF8, 0, input.c_str(), static_cast<int>(input.size()), nullptr, 0, nullptr, nullptr);
    if (needed <= 0) {
        return {};
    }
    std::string out(static_cast<size_t>(needed), '\0');
    WideCharToMultiByte(
        CP_UTF8, 0, input.c_str(), static_cast<int>(input.size()), out.data(), needed, nullptr, nullptr);
    return out;
}

bool try_send_command_via_com(const wchar_t* prog_id, const std::wstring& command) {
    CLSID clsid{};
    if (FAILED(CLSIDFromProgID(prog_id, &clsid))) {
        return false;
    }

    IUnknown* unk = nullptr;
    if (FAILED(GetActiveObject(clsid, nullptr, &unk)) || !unk) {
        return false;
    }

    IDispatch* app_disp = nullptr;
    HRESULT hr = unk->QueryInterface(IID_IDispatch, reinterpret_cast<void**>(&app_disp));
    unk->Release();
    if (FAILED(hr) || !app_disp) {
        return false;
    }

    // Retrieve ActiveDocument property from Application object.
    DISPID dispid_active_doc = 0;
    LPOLESTR active_doc_name = const_cast<LPOLESTR>(L"ActiveDocument");
    hr = app_disp->GetIDsOfNames(IID_NULL, &active_doc_name, 1, LOCALE_USER_DEFAULT, &dispid_active_doc);
    if (FAILED(hr)) {
        app_disp->Release();
        return false;
    }

    DISPPARAMS no_args{};
    VARIANT doc_var{};
    VariantInit(&doc_var);
    hr = app_disp->Invoke(
        dispid_active_doc, IID_NULL, LOCALE_USER_DEFAULT, DISPATCH_PROPERTYGET, &no_args, &doc_var, nullptr, nullptr);
    app_disp->Release();
    if (FAILED(hr) || doc_var.vt != VT_DISPATCH || !doc_var.pdispVal) {
        VariantClear(&doc_var);
        return false;
    }

    IDispatch* doc_disp = doc_var.pdispVal;
    DISPID dispid_send_cmd = 0;
    LPOLESTR send_cmd_name = const_cast<LPOLESTR>(L"SendCommand");
    hr = doc_disp->GetIDsOfNames(IID_NULL, &send_cmd_name, 1, LOCALE_USER_DEFAULT, &dispid_send_cmd);
    if (FAILED(hr)) {
        VariantClear(&doc_var);
        return false;
    }

    VARIANT arg{};
    VariantInit(&arg);
    arg.vt = VT_BSTR;
    arg.bstrVal = SysAllocString(command.c_str());

    DISPPARAMS send_params{};
    send_params.rgvarg = &arg;
    send_params.cArgs = 1;

    hr = doc_disp->Invoke(
        dispid_send_cmd, IID_NULL, LOCALE_USER_DEFAULT, DISPATCH_METHOD, &send_params, nullptr, nullptr, nullptr);

    VariantClear(&arg);
    VariantClear(&doc_var);
    return SUCCEEDED(hr);
}

std::wstring query_reg_string(HKEY root, const wchar_t* subkey, const wchar_t* value_name) {
    HKEY key = nullptr;
    if (RegOpenKeyExW(root, subkey, 0, KEY_READ | KEY_WOW64_64KEY, &key) != ERROR_SUCCESS) {
        return {};
    }
    DWORD type = 0;
    DWORD bytes = 0;
    if (RegQueryValueExW(key, value_name, nullptr, &type, nullptr, &bytes) != ERROR_SUCCESS ||
        (type != REG_SZ && type != REG_EXPAND_SZ) || bytes < sizeof(wchar_t)) {
        RegCloseKey(key);
        return {};
    }
    std::wstring buf(bytes / sizeof(wchar_t), L'\0');
    if (RegQueryValueExW(key, value_name, nullptr, &type, reinterpret_cast<LPBYTE>(buf.data()), &bytes) !=
        ERROR_SUCCESS) {
        RegCloseKey(key);
        return {};
    }
    RegCloseKey(key);
    while (!buf.empty() && buf.back() == L'\0') {
        buf.pop_back();
    }
    if (type == REG_EXPAND_SZ && !buf.empty()) {
        DWORD expanded_len = ExpandEnvironmentStringsW(buf.c_str(), nullptr, 0);
        if (expanded_len > 0) {
            std::wstring expanded(expanded_len, L'\0');
            DWORD written = ExpandEnvironmentStringsW(buf.c_str(), expanded.data(), expanded_len);
            if (written > 0 && written <= expanded_len) {
                while (!expanded.empty() && expanded.back() == L'\0') {
                    expanded.pop_back();
                }
                return expanded;
            }
        }
    }
    return buf;
}

std::wstring find_host_executable(HostKind host) {
    if (host == HostKind::AutoCAD) {
        std::wstring app_path = query_reg_string(
            HKEY_LOCAL_MACHINE, L"SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\App Paths\\acad.exe", L"");
        if (!app_path.empty()) {
            return app_path;
        }
        return L"acad.exe";
    }

    std::wstring brics_path = query_reg_string(
        HKEY_LOCAL_MACHINE, L"SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\App Paths\\bricscad.exe", L"");
    if (!brics_path.empty()) {
        return brics_path;
    }
    return L"bricscad.exe";
}

bool launch_host_with_script(HostKind host, const std::wstring& lisp_cmd) {
    wchar_t temp_dir[MAX_PATH] = {};
    DWORD len = GetTempPathW(MAX_PATH, temp_dir);
    if (len == 0 || len >= MAX_PATH) {
        return false;
    }

    std::wstring scr_path = std::wstring(temp_dir) + L"cadf_open_" +
                            std::to_wstring(GetCurrentProcessId()) + L".scr";
    {
        std::ofstream out(scr_path, std::ios::binary | std::ios::trunc);
        if (!out) {
            return false;
        }
        std::string utf8 = wide_to_utf8(lisp_cmd) + "\r\n";
        out.write(utf8.data(), static_cast<std::streamsize>(utf8.size()));
    }

    std::wstring exe = find_host_executable(host);
    std::wstring cmdline = L"\"" + exe + L"\" /b \"" + scr_path + L"\"";
    std::vector<wchar_t> mutable_cmd(cmdline.begin(), cmdline.end());
    mutable_cmd.push_back(L'\0');

    STARTUPINFOW si{};
    si.cb = sizeof(si);
    PROCESS_INFORMATION pi{};
    if (!CreateProcessW(nullptr, mutable_cmd.data(), nullptr, nullptr, FALSE, 0, nullptr, nullptr, &si, &pi)) {
        return false;
    }
    CloseHandle(pi.hThread);
    CloseHandle(pi.hProcess);
    return true;
}

}  // namespace

int WINAPI wWinMain(HINSTANCE, HINSTANCE, PWSTR, int) {
    int argc = 0;
    LPWSTR* argv = CommandLineToArgvW(GetCommandLineW(), &argc);
    if (!argv) {
        return 2;
    }

    HostKind host = HostKind::AutoCAD;
    std::wstring file_path;

    for (int i = 1; i < argc; ++i) {
        std::wstring arg = argv[i];
        if (arg == L"--host" && i + 1 < argc) {
            std::wstring val = argv[++i];
            if (val == L"bricscad") {
                host = HostKind::BricsCAD;
            } else {
                host = HostKind::AutoCAD;
            }
        } else if (!arg.empty() && arg[0] != L'-') {
            file_path = arg;
        }
    }
    LocalFree(argv);

    if (file_path.empty() || has_control_chars(file_path)) {
        return 2;
    }

    wchar_t full_path[32768] = {};
    DWORD full_len = GetFullPathNameW(file_path.c_str(), 32768, full_path, nullptr);
    std::wstring resolved = (full_len > 0 && full_len < 32768) ? std::wstring(full_path) : file_path;
    if (has_control_chars(resolved)) {
        return 2;
    }

    // Use trailing \r for BricsCAD SendCommand compatibility.
    const std::wstring lisp_cmd = L"(cadf-open-new \"" + escape_lisp_path(resolved) + L"\")";
    const std::wstring com_cmd = lisp_cmd + L"\r";

    bool dispatched = false;
    HRESULT com_hr = CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED);
    if (SUCCEEDED(com_hr)) {
        const wchar_t* prog_id =
            (host == HostKind::AutoCAD) ? L"AutoCAD.Application" : L"BricscadApp.AcadApplication";
        dispatched = try_send_command_via_com(prog_id, com_cmd);
        CoUninitialize();
    }

    if (!dispatched) {
        dispatched = launch_host_with_script(host, lisp_cmd);
    }

    return dispatched ? 0 : 1;
}
