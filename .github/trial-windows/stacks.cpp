// Native x64 stack reporter for the two instances of this one test binary.
// Log symbols, source lines and process names only. No arguments, locals or memory.
#define NOMINMAX
#include <windows.h>
#include <tlhelp32.h>
#include <dbghelp.h>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <string>
#include <vector>

static void frame(HANDLE process, DWORD64 pc) {
    alignas(SYMBOL_INFO) char storage[sizeof(SYMBOL_INFO) + MAX_SYM_NAME] = {};
    auto *symbol = reinterpret_cast<SYMBOL_INFO *>(storage);
    symbol->SizeOfStruct = sizeof(SYMBOL_INFO);
    symbol->MaxNameLen = MAX_SYM_NAME;
    DWORD64 offset = 0;
    if (SymFromAddr(process, pc, &offset, symbol)) {
        printf("    %.500s+%llu", symbol->Name, offset);
    } else {
        IMAGEHLP_MODULE64 module = {};
        module.SizeOfStruct = sizeof(module);
        if (SymGetModuleInfo64(process, pc, &module))
            printf("    %s+0x%llx", module.ModuleName, pc - module.BaseOfImage);
        else
            printf("    unresolved frame");
    }
    IMAGEHLP_LINE64 line = {};
    line.SizeOfStruct = sizeof(line);
    DWORD delta = 0;
    if (SymGetLineFromAddr64(process, pc, &delta, &line)) {
        const std::string source(line.FileName);
        printf(" %s:%lu", source.substr(source.find_last_of("/\\") + 1).c_str(), line.LineNumber);
    }
    puts("");
}

static bool stacks(DWORD pid, const std::string &exe) {
    HANDLE process = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, FALSE, pid);
    if (!process) return false;
    char actual[32768];
    DWORD size = sizeof(actual);
    if (!QueryFullProcessImageNameA(process, 0, actual, &size) || _stricmp(exe.c_str(), actual)) {
        CloseHandle(process);
        return false;
    }
    const std::string dir = exe.substr(0, exe.find_last_of("/\\"));
    SymSetOptions(SYMOPT_DEFERRED_LOADS | SYMOPT_LOAD_LINES | SYMOPT_UNDNAME |
                  SYMOPT_FAIL_CRITICAL_ERRORS | SYMOPT_NO_PROMPTS);
    if (!SymInitialize(process, dir.c_str(), TRUE)) {
        printf("SymInitialize error=%lu\n", GetLastError());
        CloseHandle(process);
        return false;
    }
    HANDLE snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
    THREADENTRY32 entry = {};
    entry.dwSize = sizeof(entry);
    unsigned count = 0;
    for (BOOL ok = Thread32First(snapshot, &entry); ok; ok = Thread32Next(snapshot, &entry)) {
        if (entry.th32OwnerProcessID != pid) continue;
        printf("stack pid=%lu tid=%lu\n", pid, entry.th32ThreadID);
        HANDLE thread = OpenThread(THREAD_GET_CONTEXT | THREAD_SUSPEND_RESUME |
                                    THREAD_QUERY_INFORMATION, FALSE, entry.th32ThreadID);
        if (!thread || GetProcessIdOfThread(thread) != pid || SuspendThread(thread) == DWORD(-1)) {
            printf("    thread ended or unavailable (%lu)\n", GetLastError());
            if (thread) CloseHandle(thread);
            continue;
        }
        CONTEXT ctx = {};
        ctx.ContextFlags = CONTEXT_FULL;
        DWORD64 pcs[192];
        unsigned n = 0;
        if (GetThreadContext(thread, &ctx)) {
            STACKFRAME64 pos = {};
            pos.AddrPC.Offset = ctx.Rip;
            pos.AddrStack.Offset = ctx.Rsp;
            pos.AddrFrame.Offset = ctx.Rbp;
            pos.AddrPC.Mode = pos.AddrStack.Mode = pos.AddrFrame.Mode = AddrModeFlat;
            pcs[n++] = ctx.Rip;
            while (n < 192 && StackWalk64(IMAGE_FILE_MACHINE_AMD64, process, thread, &pos,
                    &ctx, nullptr, SymFunctionTableAccess64, SymGetModuleBase64, nullptr)) {
                if (!pos.AddrPC.Offset) break;
                pcs[n++] = pos.AddrPC.Offset;
            }
        }
        ResumeThread(thread);
        CloseHandle(thread);
        if (!n) puts("    no context");
        else ++count;
        for (unsigned i = 0; i < n; ++i) frame(process, pcs[i]);
    }
    CloseHandle(snapshot);
    SymCleanup(process);
    CloseHandle(process);
    printf("stacks pid=%lu threads=%u\n", pid, count);
    return count != 0;
}

int main(int argc, char **argv) {
    if (argc != 3) return 2;
    setvbuf(stdout, nullptr, _IONBF, 0);
    const DWORD root = strtoul(argv[1], nullptr, 10);
    if (!root) return 2;
    std::vector<DWORD> ids{root};
    HANDLE snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
    PROCESSENTRY32 entry = {};
    entry.dwSize = sizeof(entry);
    for (size_t i = 0; i < ids.size(); ++i) {
        for (BOOL ok = Process32First(snapshot, &entry); ok; ok = Process32Next(snapshot, &entry)) {
            if (entry.th32ParentProcessID != ids[i]) continue;
            printf("child pid=%lu parent=%lu image=%s\n", entry.th32ProcessID, ids[i], entry.szExeFile);
            ids.push_back(entry.th32ProcessID);
        }
    }
    CloseHandle(snapshot);
    // Child first, since the outer test is normally waiting in Command::output.
    unsigned captured = 0;
    for (auto it = ids.rbegin(); it != ids.rend(); ++it)
        if (stacks(*it, argv[2])) ++captured;
    return captured ? 0 : 1;
}
