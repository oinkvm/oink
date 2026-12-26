#pragma once

#include <windows.h>
#include <objbase.h>
#include <taskschd.h>
#include <xmllite.h>

#include <algorithm>
#include <cstring>
#include <map>
#include <string>
#include <utility>
#include <vector>

namespace oink_task_cleanup {

// The MSI and the standalone tool translate the same events to their
// respective logs. The caller initializes COM and supplies the fixed product
// root. This code never launches a task or changes Scheduler configuration.
enum class Event { found, removed, failed };
using Log = void(*)(void*, Event, const wchar_t*, const wchar_t*, DWORD);

namespace detail {
using Text = std::wstring;
constexpr auto prefix = L"OinkUpdate-";
constexpr auto taskNamespace = L"http://schemas.microsoft.com/windows/2004/02/mit/task";
constexpr auto cache = L"SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Schedule\\TaskCache";

inline Text child(const Text& a, const Text& b) { return a + L"\\" + b; }
inline bool equal(const Text& a, const Text& b) {
    return CompareStringOrdinal(a.c_str(), -1, b.c_str(), -1, TRUE) == CSTR_EQUAL;
}
inline bool absent(DWORD code) {
    return code == ERROR_FILE_NOT_FOUND || code == ERROR_PATH_NOT_FOUND ||
        code == static_cast<DWORD>(HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND));
}
inline bool taskName(const Text& name) {
    const auto size = wcslen(prefix);
    return name.size() == size + 32 && equal(name.substr(0, size), prefix) &&
        name.find_first_not_of(L"0123456789abcdefABCDEF", size) == Text::npos;
}
inline bool taskId(const Text& id) {
    GUID parsed{};
    return id.size() == 38 && id.front() == L'{' && id.back() == L'}' &&
        SUCCEEDED(CLSIDFromString(id.c_str(), &parsed));
}
inline Text worker(const Text& root, const Text& name) {
    return child(root, L"maintenance\\transactions\\" + name.substr(wcslen(prefix)) + L"\\worker.exe");
}

struct Sink {
    Log log;
    void* context;
    void event(Event kind, const Text& object, const wchar_t* action, DWORD code = 0) const {
        log(context, kind, object.c_str(), action, code);
    }
    bool result(const Text& object, const wchar_t* action, DWORD code) const {
        if (!code) event(Event::removed, object, action);
        else if (!absent(code)) event(Event::failed, object, action, code);
        return !code || absent(code);
    }
};

template<class T> struct Com {
    T* handle = nullptr;
    ~Com() { if (handle) handle->Release(); }
    T* operator->() const { return handle; }
};
struct String {
    BSTR handle = nullptr;
    explicit String(const wchar_t* value = nullptr) : handle(value ? SysAllocString(value) : nullptr) {}
    ~String() { SysFreeString(handle); }
    Text text() const { return handle ? Text(handle, SysStringLen(handle)) : Text{}; }
};
struct Service {
    SC_HANDLE handle;
    ~Service() { if (handle) CloseServiceHandle(handle); }
};
struct File {
    HANDLE handle = INVALID_HANDLE_VALUE;
    explicit File(HANDLE value = INVALID_HANDLE_VALUE) : handle(value) {}
    File(File&& other) noexcept : handle(std::exchange(other.handle, INVALID_HANDLE_VALUE)) {}
    File(const File&) = delete;
    File& operator=(const File&) = delete;
    ~File() { if (handle != INVALID_HANDLE_VALUE) CloseHandle(handle); }
};
struct Key {
    HKEY handle = nullptr;
    ~Key() { if (handle) RegCloseKey(handle); }
};

inline DWORD schedulerState(DWORD& current) {
    const Service manager{OpenSCManagerW(nullptr, nullptr, SC_MANAGER_CONNECT)};
    if (!manager.handle) return GetLastError();
    const Service scheduler{OpenServiceW(manager.handle, L"Schedule", SERVICE_QUERY_STATUS)};
    if (!scheduler.handle) return GetLastError();
    SERVICE_STATUS_PROCESS state{};
    DWORD bytes = 0;
    if (!QueryServiceStatusEx(scheduler.handle, SC_STATUS_PROCESS_INFO,
            reinterpret_cast<BYTE*>(&state), sizeof(state), &bytes)) return GetLastError();
    current = state.dwCurrentState;
    return ERROR_SUCCESS;
}

inline DWORD requireSchedulerState(DWORD expected) {
    DWORD current = 0;
    const auto code = schedulerState(current);
    if (code) return code;
    if (current == expected) return ERROR_SUCCESS;
    return current == SERVICE_RUNNING ? ERROR_SERVICE_ALREADY_RUNNING : ERROR_SERVICE_NOT_ACTIVE;
}

inline DWORD stopped() { return requireSchedulerState(SERVICE_STOPPED); }

inline HRESULT online(const Text& program, bool dry, const Sink& sink, Com<ITaskFolder>& root) {
    Com<ITaskService> service;
    HRESULT hr = CoCreateInstance(__uuidof(TaskScheduler), nullptr, CLSCTX_INPROC_SERVER,
        IID_PPV_ARGS(&service.handle));
    VARIANT empty{};
    if (SUCCEEDED(hr)) hr = service->Connect(empty, empty, empty, empty);
    String path(L"\\");
    if (SUCCEEDED(hr)) hr = path.handle ? service->GetFolder(path.handle, &root.handle) : E_OUTOFMEMORY;
    Com<IRegisteredTaskCollection> list;
    if (SUCCEEDED(hr)) hr = root->GetTasks(TASK_ENUM_HIDDEN, &list.handle);
    LONG count = 0;
    if (SUCCEEDED(hr)) hr = list->get_Count(&count);
    if (FAILED(hr)) return hr;

    std::vector<Text> owned;
    for (LONG index = 1; index <= count; ++index) {
        VARIANT ordinal{};
        ordinal.vt = VT_I4;
        ordinal.lVal = index;
        Com<IRegisteredTask> task;
        String name;
        hr = list->get_Item(ordinal, &task.handle);
        if (SUCCEEDED(hr)) hr = task->get_Name(&name.handle);
        if (FAILED(hr)) {
            sink.event(Event::failed, prefix, L"Task Scheduler task name", static_cast<DWORD>(hr));
            continue;
        }
        const auto label = name.text();
        if (!taskName(label)) continue;
        Com<ITaskDefinition> definition;
        Com<IActionCollection> actions;
        Com<IAction> action;
        Com<IExecAction> execute;
        String image;
        LONG actionCount = 0;
        hr = task->get_Definition(&definition.handle);
        if (SUCCEEDED(hr)) hr = definition->get_Actions(&actions.handle);
        if (SUCCEEDED(hr)) hr = actions->get_Count(&actionCount);
        if (SUCCEEDED(hr) && actionCount != 1) hr = HRESULT_FROM_WIN32(ERROR_INVALID_DATA);
        if (SUCCEEDED(hr)) hr = actions->get_Item(1, &action.handle);
        if (SUCCEEDED(hr)) hr = action->QueryInterface(IID_PPV_ARGS(&execute.handle));
        if (SUCCEEDED(hr)) hr = execute->get_Path(&image.handle);
        if (FAILED(hr)) {
            sink.event(Event::failed, label, L"Scheduled task action ownership", static_cast<DWORD>(hr));
        } else if (equal(image.text(), worker(program, label))) {
            owned.push_back(label);
        }
    }
    for (const auto& label : owned) {
        String name(label.c_str());
        if (dry) sink.event(Event::found, label, L"Task Scheduler");
        else sink.result(label, L"ITaskFolder::DeleteTask", name.handle ?
            static_cast<DWORD>(root->DeleteTask(name.handle, 0)) : ERROR_OUTOFMEMORY);
    }
    // Enumeration succeeded. Individual failures never authorize an
    // offline edit while the live service owns the cache.
    return S_OK;
}

inline DWORD openKey(const Text& path, REGSAM access, Key& result) {
    HKEY root = HKEY_LOCAL_MACHINE;
    Key parent;
    size_t start = 0;
    for (;;) {
        const auto end = path.find(L'\\', start);
        const auto leaf = path.substr(start, end == Text::npos ? end : end - start);
        Key next;
        const auto status = RegOpenKeyExW(root, leaf.c_str(), REG_OPTION_OPEN_LINK,
            (end == Text::npos ? access : KEY_QUERY_VALUE) | KEY_QUERY_VALUE | KEY_WOW64_64KEY,
            &next.handle);
        if (status != ERROR_SUCCESS) return static_cast<DWORD>(status);
        DWORD type = 0;
        const auto linked = RegQueryValueExW(next.handle, L"SymbolicLinkValue", nullptr, &type, nullptr, nullptr);
        if (linked == ERROR_SUCCESS && type == REG_LINK) return ERROR_INVALID_DATA;
        if (linked != ERROR_SUCCESS && !absent(static_cast<DWORD>(linked))) return static_cast<DWORD>(linked);
        if (end == Text::npos) {
            result.handle = std::exchange(next.handle, nullptr);
            return ERROR_SUCCESS;
        }
        if (parent.handle) RegCloseKey(parent.handle);
        parent.handle = std::exchange(next.handle, nullptr);
        root = parent.handle;
        start = end + 1;
    }
}

inline DWORD readString(HKEY key, const wchar_t* name, Text& value) {
    wchar_t buffer[512]{};
    DWORD type = 0, length = sizeof(buffer);
    const auto status = static_cast<DWORD>(RegQueryValueExW(key, name, nullptr, &type,
        reinterpret_cast<BYTE*>(buffer), &length));
    if (status) return status;
    if (type != REG_SZ || !length || length % sizeof(wchar_t) || length > sizeof(buffer)) return ERROR_INVALID_DATA;
    auto end = buffer + length / sizeof(wchar_t);
    // On Win10 TaskCache REG_SZ data may contain more than one trailing NUL.
    // Embedded NUL followed by any other data is invalid ownership evidence.
    while (end != buffer && !end[-1]) --end;
    if (end == buffer || std::find(buffer, end, L'\0') != end) return ERROR_INVALID_DATA;
    value.assign(buffer, end);
    return ERROR_SUCCESS;
}

inline DWORD readString(const Text& path, const wchar_t* name, Text& value) {
    Key key;
    const auto status = openKey(path, KEY_QUERY_VALUE, key);
    return status ? status : readString(key.handle, name, value);
}

struct ActionBytes {
    const BYTE* next;
    size_t left;

    template<class T> bool read(T& value) {
        if (left < sizeof(value)) return false;
        std::memcpy(&value, next, sizeof(value));
        next += sizeof(value);
        left -= sizeof(value);
        return true;
    }
    bool text(Text& value) {
        DWORD length = 0;
        if (!read(length) || length > left || length % sizeof(wchar_t)) return false;
        value.resize(length / sizeof(wchar_t));
        std::memcpy(value.data(), next, length);
        next += length;
        left -= length;
        return value.find(L'\0') == Text::npos;
    }
};

inline DWORD cachedCommand(HKEY key, Text& command) {
    BYTE buffer[4096]{};
    DWORD type = 0, length = sizeof(buffer);
    const auto status = static_cast<DWORD>(RegQueryValueExW(key, L"Actions", nullptr, &type, buffer, &length));
    if (status) return status;
    if (type != REG_BINARY || length > sizeof(buffer)) return ERROR_INVALID_DATA;
    // Windows 10 22H2 writes Actions v3 as a context followed by the action
    // records. A single Exec (0x6666) has an ID, command, arguments, working
    // directory and a trailing flags word. Strings have a byte count and
    // no terminating NUL. Require the entire observed shape so a command
    // occurring inside another action or an argument cannot prove ownership.
    ActionBytes reader{buffer, length};
    WORD version = 0, action = 0, flags = 0;
    Text context, id, arguments, workingDirectory;
    if (!reader.read(version) || version != 3 || !reader.text(context) ||
        !reader.read(action) || action != 0x6666 || !reader.text(id) ||
        !reader.text(command) || !reader.text(arguments) || !reader.text(workingDirectory) ||
        !reader.read(flags) || flags || reader.left) return ERROR_INVALID_DATA;
    return ERROR_SUCCESS;
}

template<class Visit>
inline DWORD enumerateKeys(HKEY parent, Visit visit) {
    for (DWORD i = 0;; ++i) {
        wchar_t name[256];
        DWORD length = ARRAYSIZE(name);
        const auto code = RegEnumKeyExW(parent, i, name, &length, nullptr, nullptr, nullptr, nullptr);
        if (code == ERROR_NO_MORE_ITEMS) return ERROR_SUCCESS;
        if (code != ERROR_SUCCESS) return static_cast<DWORD>(code);
        const auto result = visit(Text(name, length));
        if (result) return result;
    }
}

template<class Visit>
inline void subkeys(const Text& path, const Sink& sink, Visit visit) {
    Key key;
    const auto opened = openKey(path, KEY_ENUMERATE_SUB_KEYS, key);
    if (opened) {
        if (!absent(opened)) sink.event(Event::failed, path, L"RegOpenKeyEx(TaskCache)", opened);
        return;
    }
    const auto code = enumerateKeys(key.handle, [&](const Text& name) -> DWORD {
        visit(name);
        return ERROR_SUCCESS;
    });
    if (code) sink.event(Event::failed, path, L"RegEnumKeyEx(TaskCache)", code);
}

inline bool eraseKey(HKEY key, const Text& path, const Sink& sink) {
    const auto state = stopped();
    if (state) return sink.result(path, L"QueryServiceStatusEx(Schedule)", state);
    // These are TaskCache leaf keys. Delete the checked key handle and let
    // Windows refuse a nonempty key. A path-based delete could be redirected.
    using Delete = LONG(NTAPI*)(HANDLE);
    const auto remove = reinterpret_cast<Delete>(reinterpret_cast<void*>(
        GetProcAddress(GetModuleHandleW(L"ntdll.dll"), "NtDeleteKey")));
    if (!remove) return sink.result(path, L"GetProcAddress(NtDeleteKey)", ERROR_PROC_NOT_FOUND);
    const auto status = remove(key);
    return sink.result(path, L"NtDeleteKey(TaskCache; NTSTATUS)", status >= 0 ? 0 : static_cast<DWORD>(status));
}

inline bool eraseKey(const Text& path, const Sink& sink) {
    Key key;
    const auto opened = openKey(path, DELETE, key);
    if (absent(opened)) return true;
    if (opened) return sink.result(path, L"RegOpenKeyEx(TaskCache delete)", opened);
    return eraseKey(key.handle, path, sink);
}

inline bool flushCache(const Sink& sink) {
    Key key;
    const auto opened = openKey(cache, KEY_QUERY_VALUE, key);
    const auto status = opened ? opened : static_cast<DWORD>(RegFlushKey(key.handle));
    if (status) sink.event(Event::failed, cache, L"RegFlushKey(TaskCache)", status);
    return !status;
}

inline DWORD pinDirectories(const Text& path, std::vector<File>& pins) {
    for (size_t end = path.find(L'\\', 3);; end = path.find(L'\\', end + 1)) {
        const auto piece = path.substr(0, end);
        File handle(CreateFileW(piece.c_str(), FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ, nullptr, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, nullptr));
        if (handle.handle == INVALID_HANDLE_VALUE) return GetLastError();
        FILE_ATTRIBUTE_TAG_INFO info{};
        if (!GetFileInformationByHandleEx(handle.handle, FileAttributeTagInfo, &info, sizeof(info))) return GetLastError();
        if (!(info.FileAttributes & FILE_ATTRIBUTE_DIRECTORY) || (info.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT))
            return ERROR_REPARSE_TAG_INVALID;
        pins.push_back(std::move(handle));
        if (end == Text::npos) return ERROR_SUCCESS;
    }
}

inline HRESULT xmlCommand(HANDLE file, Text& command) {
    LARGE_INTEGER size{};
    if (!GetFileSizeEx(file, &size)) return HRESULT_FROM_WIN32(GetLastError());
    if (size.QuadPart < 1 || size.QuadPart > 1024 * 1024) return HRESULT_FROM_WIN32(ERROR_INVALID_DATA);
    std::vector<BYTE> xml(static_cast<size_t>(size.QuadPart));
    DWORD bytes = 0;
    if (!ReadFile(file, xml.data(), static_cast<DWORD>(xml.size()), &bytes, nullptr)) return HRESULT_FROM_WIN32(GetLastError());
    if (bytes != xml.size()) return HRESULT_FROM_WIN32(ERROR_READ_FAULT);
    Com<IStream> stream;
    HRESULT hr = CreateStreamOnHGlobal(nullptr, TRUE, &stream.handle);
    if (SUCCEEDED(hr)) hr = stream->Write(xml.data(), bytes, nullptr);
    if (SUCCEEDED(hr)) hr = stream->Seek({}, STREAM_SEEK_SET, nullptr);
    Com<IXmlReader> reader;
    if (SUCCEEDED(hr)) hr = CreateXmlReader(IID_IXmlReader, reinterpret_cast<void**>(&reader.handle), nullptr);
    if (SUCCEEDED(hr)) hr = reader->SetProperty(XmlReaderProperty_DtdProcessing, DtdProcessing_Prohibit);
    if (SUCCEEDED(hr)) hr = reader->SetInput(stream.handle);
    if (FAILED(hr)) return hr;

    bool root = false, actions = false, execute = false, collecting = false;
    unsigned actionGroups = 0, executions = 0, commands = 0;
    XmlNodeType node{};
    while ((hr = reader->Read(&node)) == S_OK) {
        UINT depth = 0;
        if (FAILED(hr = reader->GetDepth(&depth))) return hr;
        if (node == XmlNodeType_Element) {
            const wchar_t* name = nullptr;
            const wchar_t* uri = nullptr;
            if (FAILED(hr = reader->GetLocalName(&name, nullptr)) || FAILED(hr = reader->GetNamespaceUri(&uri, nullptr)))
                return hr;
            const bool canonical = uri && wcscmp(uri, taskNamespace) == 0;
            if (!depth) {
                root = canonical && wcscmp(name, L"Task") == 0;
                if (!root) return HRESULT_FROM_WIN32(ERROR_INVALID_DATA);
            } else if (depth == 1 && canonical && wcscmp(name, L"Actions") == 0) {
                if (++actionGroups != 1 || reader->IsEmptyElement()) return HRESULT_FROM_WIN32(ERROR_INVALID_DATA);
                actions = true;
            } else if (depth == 2 && actions) {
                if (!canonical || wcscmp(name, L"Exec") || ++executions != 1 || reader->IsEmptyElement())
                    return HRESULT_FROM_WIN32(ERROR_INVALID_DATA);
                execute = true;
            } else if (depth == 3 && execute && canonical && wcscmp(name, L"Command") == 0) {
                if (++commands != 1 || reader->IsEmptyElement()) return HRESULT_FROM_WIN32(ERROR_INVALID_DATA);
                collecting = true;
            } else if (collecting) return HRESULT_FROM_WIN32(ERROR_INVALID_DATA);
        } else if (node == XmlNodeType_EndElement) {
            // XmlLite reports the depth before processing the node, so a
            // closing tag is one deeper than its opening tag. On actual
            // Scheduler XML this keeps the following indentation out of
            // Command without altering whitespace inside the element.
            if (depth == 4) collecting = false;
            if (depth == 3) execute = false;
            if (depth == 2) actions = false;
        } else if (collecting && (node == XmlNodeType_Text || node == XmlNodeType_CDATA || node == XmlNodeType_Whitespace)) {
            const wchar_t* value = nullptr;
            UINT length = 0;
            if (FAILED(hr = reader->GetValue(&value, &length))) return hr;
            if (length >= 32768 || command.size() + length >= 32768) return HRESULT_FROM_WIN32(ERROR_INVALID_DATA);
            command.append(value, length);
        }
    }
    if (FAILED(hr)) return hr;
    return root && actionGroups == 1 && executions == 1 && commands == 1 && !command.empty()
        ? S_OK : HRESULT_FROM_WIN32(ERROR_INVALID_DATA);
}

// Task Scheduler can retain the XML across a power loss without retaining
// the corresponding TaskCache registration. COM enumeration alone cannot
// establish that the product's files in this directory are gone.
struct TaskDirectory {
    Text path;
    std::vector<File> pins;

    DWORD open() {
        wchar_t system[MAX_PATH];
        const auto length = GetSystemDirectoryW(system, ARRAYSIZE(system));
        if (!length || length >= ARRAYSIZE(system))
            return length ? ERROR_INSUFFICIENT_BUFFER : GetLastError();
        path = child(Text(system, length), L"Tasks");
        return pinDirectories(path, pins);
    }

    template<class Visit>
    void list(const Sink& sink, Visit visit) const {
        WIN32_FIND_DATAW record{};
        const auto search = FindFirstFileW(child(path, Text(prefix) + L"*").c_str(), &record);
        if (search == INVALID_HANDLE_VALUE) {
            const auto code = GetLastError();
            if (!absent(code)) sink.event(Event::failed, path, L"FindFirstFile(tasks)", code);
            return;
        }
        do {
            if (taskName(record.cFileName)) visit(Text(record.cFileName));
        } while (FindNextFileW(search, &record));
        const auto code = GetLastError();
        FindClose(search);
        if (code != ERROR_NO_MORE_FILES) sink.event(Event::failed, path, L"FindNextFile(tasks)", code);
    }
};

inline File openTaskFile(const Text& path, bool dry) {
    return File(CreateFileW(path.c_str(), FILE_READ_DATA | FILE_READ_ATTRIBUTES | (dry ? 0 : DELETE),
        FILE_SHARE_READ, nullptr, OPEN_EXISTING,
        FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS, nullptr));
}

inline HRESULT ownsTaskXml(HANDLE file, const Text& program, const Text& name) {
    BY_HANDLE_FILE_INFORMATION attributes{};
    if (!GetFileInformationByHandle(file, &attributes)) return HRESULT_FROM_WIN32(GetLastError());
    if (attributes.nNumberOfLinks != 1 ||
        (attributes.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)))
        return HRESULT_FROM_WIN32(ERROR_INVALID_DATA);
    Text command;
    const auto hr = xmlCommand(file, command);
    if (FAILED(hr)) return hr;
    return equal(command, worker(program, name)) ? S_OK : S_FALSE;
}

inline void eraseTaskFile(File& file, const Text& path, const Sink& sink) {
    FILE_DISPOSITION_INFO_EX disposition{FILE_DISPOSITION_FLAG_DELETE |
        FILE_DISPOSITION_FLAG_POSIX_SEMANTICS | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE};
    if (!SetFileInformationByHandle(file.handle, FileDispositionInfoEx, &disposition, sizeof(disposition))) {
        sink.event(Event::failed, path, L"FileDispositionInfoEx(task)", GetLastError());
        return;
    }
    if (!CloseHandle(std::exchange(file.handle, INVALID_HANDLE_VALUE))) {
        sink.event(Event::failed, path, L"CloseHandle(task)", GetLastError());
        return;
    }

    // Check the original name after closing the inspected DELETE handle.
    // A reused name is evidence to report; it does not authorize another delete.
    const File remaining(CreateFileW(path.c_str(), FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, nullptr, OPEN_EXISTING,
        FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS, nullptr));
    const auto result = remaining.handle == INVALID_HANDLE_VALUE ? GetLastError() : ERROR_FILE_EXISTS;
    if (absent(result)) sink.event(Event::removed, path, L"FileDispositionInfoEx(task)");
    else sink.event(Event::failed, path, L"Read back task XML deletion", result);
}

inline DWORD absentFromTaskCache(const Text& name) {
    Key treeEntry;
    const auto tree = openKey(child(child(cache, L"Tree"), name), KEY_QUERY_VALUE, treeEntry);
    if (!tree) return ERROR_ALREADY_EXISTS;
    if (!absent(tree)) return tree;

    const File changed(CreateEventW(nullptr, TRUE, FALSE, nullptr));
    if (!changed.handle) return GetLastError();

    const auto directory = child(cache, L"Tasks");
    Key tasks;
    const auto opened = openKey(directory, KEY_ENUMERATE_SUB_KEYS | KEY_NOTIFY, tasks);
    if (opened) return opened;

    // Paths are stored under GUID keys. A concurrent cache mutation can
    // invalidate the reverse enumeration even if the exact Tree name is absent.
    const auto subscribed = static_cast<DWORD>(RegNotifyChangeKeyValue(tasks.handle, TRUE,
        REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET, changed.handle, TRUE));
    if (subscribed) return subscribed;
    const auto scan = enumerateKeys(tasks.handle, [&](const Text& id) -> DWORD {
        if (!taskId(id)) return ERROR_INVALID_DATA;
        Text registeredPath;
        const auto code = readString(child(directory, id), L"Path", registeredPath);
        if (code) return code;
        return equal(registeredPath, child(L"", name)) ? ERROR_ALREADY_EXISTS : ERROR_SUCCESS;
    });
    if (scan) return scan;
    const auto observed = WaitForSingleObject(changed.handle, 0);
    if (observed != WAIT_TIMEOUT) return observed == WAIT_FAILED ? GetLastError() : ERROR_RETRY;

    const auto currentTree = openKey(child(child(cache, L"Tree"), name), KEY_QUERY_VALUE, treeEntry);
    return absent(currentTree) ? ERROR_SUCCESS : currentTree ? currentTree : ERROR_ALREADY_EXISTS;
}

inline void onlineOrphans(ITaskFolder* root, const Text& program, bool dry, const Sink& sink) {
    TaskDirectory directory;
    const auto opened = directory.open();
    if (opened) {
        if (!absent(opened)) sink.event(Event::failed, directory.path, L"Pin Task Scheduler directory", opened);
        return;
    }
    directory.list(sink, [&](const Text& name) {
        const auto path = child(directory.path, name);
        auto file = openTaskFile(path, dry);
        if (file.handle == INVALID_HANDLE_VALUE) {
            const auto code = GetLastError();
            if (!absent(code)) sink.event(Event::failed, path, L"Open task XML", code);
            return;
        }

        const auto ownership = ownsTaskXml(file.handle, program, name);
        if (ownership == S_FALSE) return;
        if (FAILED(ownership)) {
            sink.event(Event::failed, path, L"Task XML action ownership", static_cast<DWORD>(ownership));
            return;
        }

        String label(name.c_str());
        Com<IRegisteredTask> registered;
        const auto readTask = label.handle ? root->GetTask(label.handle, &registered.handle) : E_OUTOFMEMORY;
        if (SUCCEEDED(readTask)) {
            if (!dry) sink.event(Event::failed, path, L"Registered task XML remains", ERROR_ALREADY_EXISTS);
            return;
        }
        if (readTask != HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND) &&
            readTask != HRESULT_FROM_WIN32(ERROR_PATH_NOT_FOUND)) {
            sink.event(Event::failed, path, L"ITaskFolder::GetTask", static_cast<DWORD>(readTask));
            return;
        }
        const auto cacheState = absentFromTaskCache(name);
        if (cacheState) {
            sink.event(Event::failed, path, L"Confirm task absent from TaskCache", cacheState);
            return;
        }
        const auto running = requireSchedulerState(SERVICE_RUNNING);
        if (running) {
            sink.event(Event::failed, path, L"QueryServiceStatusEx(Schedule)", running);
            return;
        }
        // This handle denies writes and rename/delete sharing from discovery
        // through disposition. Only the inspected XML is removed. The live
        // Scheduler retains ownership of every registry entry.
        if (dry) sink.event(Event::found, path, L"Orphaned task XML");
        else eraseTaskFile(file, path, sink);
    });
}

struct OrdinalLess {
    bool operator()(const Text& a, const Text& b) const {
        return CompareStringOrdinal(a.c_str(), -1, b.c_str(), -1, TRUE) == CSTR_LESS_THAN;
    }
};
struct Candidate {
    Text treeId, taskId;
    bool fromTree = false, invalid = false;
};

inline void offline(const Text& program, bool dry, const Sink& sink) {
    // Microsoft's repair procedure describes these exact caches. Use it
    // only without a live server and bind all keys to the Oink task action.
    // https://learn.microsoft.com/en-us/troubleshoot/windows-client/system-management-components/task-schedular-service-is-not-available
    const auto tree = child(cache, L"Tree");
    const auto tasks = child(cache, L"Tasks");
    std::map<Text, Candidate, OrdinalLess> entries;
    subkeys(tree, sink, [&](const Text& name) {
        if (!taskName(name)) return;
        auto& item = entries[name];
        item.fromTree = true;
        const auto code = readString(child(tree, name), L"Id", item.treeId);
        item.invalid = code || !taskId(item.treeId);
        if (item.invalid) sink.event(Event::failed, name, L"TaskCache Tree Id", code ? code : ERROR_INVALID_DATA);
    });
    subkeys(tasks, sink, [&](const Text& id) {
        if (!taskId(id)) return;
        Text path;
        if (readString(child(tasks, id), L"Path", path) || path.empty() ||
            path.front() != L'\\' || !taskName(path.substr(1))) return;
        auto& item = entries[path.substr(1)];
        if (!item.taskId.empty() && !equal(item.taskId, id)) {
            item.invalid = true;
            sink.event(Event::failed, path, L"Duplicate TaskCache task path", ERROR_INVALID_DATA);
        } else item.taskId = id;
    });

    TaskDirectory directory;
    const auto pinned = directory.open();
    if (pinned && !absent(pinned)) {
        sink.event(Event::failed, directory.path, L"Pin Task Scheduler directory", pinned);
        return;
    }
    if (!pinned) directory.list(sink, [&](const Text& name) { entries.try_emplace(name); });

    for (const auto& [name, item] : entries) {
        if (item.invalid) continue;
        if (!item.treeId.empty() && !item.taskId.empty() && !equal(item.treeId, item.taskId)) {
            sink.event(Event::failed, name, L"TaskCache Tree and Tasks identity", ERROR_INVALID_DATA);
            continue;
        }
        const auto id = item.taskId.empty() ? item.treeId : item.taskId;
        const auto taskKey = child(tasks, id);
        Key verifiedTask;
        if (!id.empty()) {
            Text path;
            const auto opened = openKey(taskKey, KEY_QUERY_VALUE | (dry ? 0 : DELETE), verifiedTask);
            const auto code = opened ? opened : readString(verifiedTask.handle, L"Path", path);
            if ((!code && !equal(path, L"\\" + name)) || (code && !absent(opened))) {
                sink.event(Event::failed, name, L"TaskCache Tasks Path", code ? code : ERROR_INVALID_DATA);
                continue;
            }
        }
        const auto state = stopped();
        if (state) {
            sink.event(Event::failed, name, L"QueryServiceStatusEx(Schedule)", state);
            continue;
        }
        const auto path = child(directory.path, name);
        auto file = pinned ? File() : openTaskFile(path, dry);
        const bool hasFile = file.handle != INVALID_HANDLE_VALUE;
        const auto openError = pinned ? pinned : GetLastError();
        if (hasFile) {
            const auto ownership = ownsTaskXml(file.handle, program, name);
            if (ownership == S_FALSE) continue;
            if (FAILED(ownership)) {
                sink.event(Event::failed, path, L"Task XML action ownership", static_cast<DWORD>(ownership));
                continue;
            }
        } else {
            if (!absent(openError) || !verifiedTask.handle) {
                sink.event(Event::failed, path, L"Open verified task action", openError);
                continue;
            }
            Text image;
            const auto code = cachedCommand(verifiedTask.handle, image);
            if (code || !equal(image, worker(program, name))) {
                sink.event(Event::failed, taskKey, L"TaskCache Actions ownership", code ? code : ERROR_INVALID_DATA);
                continue;
            }
        }
        if (dry) {
            sink.event(Event::found, name, hasFile ? L"Task XML" : L"TaskCache Actions");
            continue;
        }

        // Keep the last ownership proof until the other removals are
        // durable. Windows lazily flushes registry changes, so deleting
        // the XML first could leave a resurrected, unverifiable Tree row
        // after power loss. Without XML the last proof is the Tasks key.
        bool ok = true;
        if (!id.empty()) {
            for (const auto* group : {L"Boot", L"Logon", L"Plain", L"Maintenance"})
                ok = eraseKey(child(child(cache, group), id), sink) && ok;
            if (ok && item.fromTree) ok = eraseKey(child(tree, name), sink);
            if (ok && !hasFile) ok = flushCache(sink);
            if (ok && verifiedTask.handle) {
                ok = eraseKey(verifiedTask.handle, taskKey, sink);
                const auto closed = static_cast<DWORD>(RegCloseKey(std::exchange(verifiedTask.handle, nullptr)));
                if (closed) {
                    sink.event(Event::failed, taskKey, L"RegCloseKey(TaskCache)", closed);
                    ok = false;
                }
            }
            if (ok) ok = flushCache(sink);
        }
        if (!ok || !hasFile) continue;
        const auto stillStopped = stopped();
        if (stillStopped) {
            sink.event(Event::failed, path, L"QueryServiceStatusEx(Schedule)", stillStopped);
            continue;
        }
        eraseTaskFile(file, path, sink);
    }
}
}

inline void remove(const std::wstring& verifiedProgramRoot, bool reportOnly, Log log, void* context) {
    const detail::Sink sink{log, context};
    DWORD state = 0;
    auto status = detail::schedulerState(state);
    if (status) {
        sink.event(Event::failed, detail::prefix, L"QueryServiceStatusEx(Schedule)", status);
        return;
    }
    // A stopped Scheduler can return a successful but empty COM collection.
    if (state == SERVICE_STOPPED) {
        detail::offline(verifiedProgramRoot, reportOnly, sink);
        return;
    }
    if (state != SERVICE_RUNNING) {
        sink.event(Event::failed, detail::prefix, L"QueryServiceStatusEx(Schedule)", ERROR_SERVICE_NOT_ACTIVE);
        return;
    }
    detail::Com<ITaskFolder> folder;
    const auto online = detail::online(verifiedProgramRoot, reportOnly, sink, folder);
    // Recheck even on S_OK: Schedule can stop during COM enumeration.
    status = detail::schedulerState(state);
    if (status) {
        sink.event(Event::failed, detail::prefix, L"QueryServiceStatusEx(Schedule)", status);
    } else if (state == SERVICE_STOPPED) {
        detail::offline(verifiedProgramRoot, reportOnly, sink);
    } else if (FAILED(online)) {
        sink.event(Event::failed, detail::prefix, L"Task Scheduler enumeration", static_cast<DWORD>(online));
    } else if (state == SERVICE_RUNNING) {
        detail::onlineOrphans(folder.handle, verifiedProgramRoot, reportOnly, sink);
    } else {
        sink.event(Event::failed, detail::prefix, L"QueryServiceStatusEx(Schedule)", ERROR_SERVICE_NOT_ACTIVE);
    }
}

}
