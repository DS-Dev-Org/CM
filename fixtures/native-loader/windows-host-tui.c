#define _WIN32_WINNT 0x0A00
#include <windows.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <wchar.h>

#if defined(_M_ARM64) && !defined(_M_ARM64EC)
#define CM_HOST_TUI_MACHINE IMAGE_FILE_MACHINE_ARM64
#elif defined(_M_X64) && !defined(_M_ARM64EC)
#define CM_HOST_TUI_MACHINE IMAGE_FILE_MACHINE_AMD64
#else
#error The Host terminal fixture requires native Windows x64 or ARM64 MSVC.
#endif

typedef struct {
    HANDLE pipe;
    DWORD bytes, error;
} Drain;

static BOOL write_all(HANDLE handle, const void *bytes, DWORD length) {
    DWORD written;
    return WriteFile(handle, bytes, length, &written, NULL) && written == length;
}

static DWORD WINAPI drain_output(LPVOID argument) {
    Drain *drain = argument;
    HANDLE output = GetStdHandle(STD_OUTPUT_HANDLE);
    unsigned char block[4096];
    DWORD count;
    for (;;) {
        if (!ReadFile(drain->pipe, block, sizeof(block), &count, NULL)) {
            drain->error = GetLastError();
            break;
        }
        if (!count || !write_all(output, block, count)) {
            drain->error = ERROR_WRITE_FAULT;
            break;
        }
        drain->bytes += count;
    }
    return 0;
}

static int hex_digit(char digit) {
    if (digit >= '0' && digit <= '9') return digit - '0';
    if (digit >= 'a' && digit <= 'f') return digit - 'a' + 10;
    return -1;
}

static BOOL send_input(HANDLE input, const char *text, size_t length) {
    unsigned char bytes[512];
    if (!length || length % 2 || length / 2 > sizeof(bytes)) return FALSE;
    for (size_t i = 0; i < length; i += 2) {
        int high = hex_digit(text[i]), low = hex_digit(text[i + 1]);
        if (high < 0 || low < 0) return FALSE;
        bytes[i / 2] = (unsigned char)((high << 4) | low);
    }
    return write_all(input, bytes, (DWORD)(length / 2));
}

int wmain(int argc, wchar_t **argv) {
    if (argc != 3 || wcschr(argv[1], L'"') || wcschr(argv[2], L'"')) return 2;
    STARTUPINFOEXW startup = {0};
    PROCESS_INFORMATION child = {0};
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION limits = {0};
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION accounting = {0};
    HANDLE in_read = NULL, in_write = NULL, out_read = NULL, out_write = NULL, reader = NULL, job = NULL;
    HANDLE executable = INVALID_HANDLE_VALUE;
    HPCON console = NULL;
    Drain drain = {0};
    COORD initial = {96, 28}, resized = {120, 40};
    DWORD code = STILL_ACTIVE, path_size = 4096, launch_error = ERROR_SUCCESS;
    USHORT process_machine = 0, native_machine = 0;
    SIZE_T attribute_size = 0;
    BOOL attributes = FALSE, assigned = FALSE, did_resize = FALSE, ok = FALSE;
    const char *phase = "setup";
    wchar_t command[8192], image[4096], expected_image[4096];
    if (swprintf_s(command, _countof(command), L"\"%ls\" cm --home \"%ls\" launch --", argv[1], argv[2]) < 0)
        goto done;
    if (!CreatePipe(&in_read, &in_write, NULL, 0) || !CreatePipe(&out_read, &out_write, NULL, 0)
        || FAILED(CreatePseudoConsole(initial, in_read, out_write, 0, &console))) goto done;
    CloseHandle(in_read); in_read = NULL;
    CloseHandle(out_write); out_write = NULL;
    drain.pipe = out_read;
    reader = CreateThread(NULL, 0, drain_output, &drain, 0, NULL);
    if (!reader) goto done;
    InitializeProcThreadAttributeList(NULL, 1, 0, &attribute_size);
    startup.lpAttributeList = malloc(attribute_size);
    if (!startup.lpAttributeList
        || !InitializeProcThreadAttributeList(startup.lpAttributeList, 1, 0, &attribute_size)) goto done;
    attributes = TRUE;
    if (!UpdateProcThreadAttribute(startup.lpAttributeList, 0, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE,
        console, sizeof(console), NULL, NULL)) goto done;
    startup.StartupInfo.cb = sizeof(startup);
    /* Null std handles keep the bridge pipes out of the child's ConPTY std handles. */
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    job = CreateJobObjectW(NULL, NULL);
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    if (!job || !SetInformationJobObject(job, JobObjectExtendedLimitInformation, &limits, sizeof(limits))) goto done;
    phase = "launch-image-source";
    executable = CreateFileW(argv[1], FILE_READ_ATTRIBUTES, FILE_SHARE_READ, NULL, OPEN_EXISTING,
        FILE_FLAG_OPEN_REPARSE_POINT, NULL);
    if (executable == INVALID_HANDLE_VALUE) goto done;
    DWORD expected_size = GetFinalPathNameByHandleW(executable, expected_image, _countof(expected_image), VOLUME_NAME_NT);
    if (!expected_size) goto done;
    if (expected_size >= _countof(expected_image)) {
        SetLastError(ERROR_INSUFFICIENT_BUFFER);
        goto done;
    }
    phase = "launch-create";
    if (!CreateProcessW(argv[1], command, NULL, NULL, FALSE, EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED,
        NULL, NULL, &startup.StartupInfo, &child)) goto done;
    phase = "launch-job";
    if (!AssignProcessToJobObject(job, child.hProcess)) goto done;
    assigned = TRUE;
    phase = "launch-image";
    if (!QueryFullProcessImageNameW(child.hProcess, PROCESS_NAME_NATIVE, image, &path_size)) goto done;
    if (CompareStringOrdinal(image, -1, expected_image, -1, TRUE) != CSTR_EQUAL) {
        SetLastError(ERROR_INVALID_NAME);
        goto done;
    }
    phase = "launch-machine";
    if (!IsWow64Process2(child.hProcess, &process_machine, &native_machine)) goto done;
    if (process_machine != IMAGE_FILE_MACHINE_UNKNOWN || native_machine != CM_HOST_TUI_MACHINE) {
        SetLastError(ERROR_BAD_EXE_FORMAT);
        goto done;
    }
    phase = "launch-resume";
    if (ResumeThread(child.hThread) == (DWORD)-1) goto done;
    phase = "input";
    char line[1027];
    while (fgets(line, (int)sizeof(line), stdin)) {
        size_t length = strcspn(line, "\n");
        if (line[length] != '\n') goto done;
        if (length == 1 && line[0] == 'R' && !did_resize) {
            if (FAILED(ResizePseudoConsole(console, resized))) goto done;
            did_resize = TRUE;
            fputs("CM_RESIZED\n", stderr);
            fflush(stderr);
        } else if (line[0] != 'W' || length < 2 || !send_input(in_write, line + 1, length - 1)) {
            goto done;
        }
    }
    phase = "exit";
    if (ferror(stdin) || !did_resize || WaitForSingleObject(child.hProcess, 45000) != WAIT_OBJECT_0
        || !GetExitCodeProcess(child.hProcess, &code) || code != 0
        || !QueryInformationJobObject(job, JobObjectBasicAccountingInformation, &accounting, sizeof(accounting), NULL)
        || accounting.ActiveProcesses || accounting.TotalProcesses < 2) goto done;
    phase = "drain";
    ok = TRUE;
done:
    if (!ok && !strncmp(phase, "launch-", 7)) launch_error = GetLastError();
    if (!ok && child.hProcess) {
        GetExitCodeProcess(child.hProcess, &code);
        if (assigned) TerminateJobObject(job, 2);
        else TerminateProcess(child.hProcess, 2);
    }
    if (in_write) CloseHandle(in_write);
    /* Keep the ConPTY output drain alive while closing the terminal. */
    if (console) ClosePseudoConsole(console);
    if (reader && WaitForSingleObject(reader, 10000) != WAIT_OBJECT_0) {
        ok = FALSE;
        CancelSynchronousIo(reader);
        if (WaitForSingleObject(reader, 1000) != WAIT_OBJECT_0) ExitProcess(2);
    }
    if (reader) CloseHandle(reader);
    if (in_read) CloseHandle(in_read);
    if (out_read) CloseHandle(out_read);
    if (out_write) CloseHandle(out_write);
    if (child.hThread) CloseHandle(child.hThread);
    if (child.hProcess) CloseHandle(child.hProcess);
    if (executable != INVALID_HANDLE_VALUE) CloseHandle(executable);
    if (job) CloseHandle(job);
    if (attributes) DeleteProcThreadAttributeList(startup.lpAttributeList);
    free(startup.lpAttributeList);
    ok = ok && drain.error == ERROR_BROKEN_PIPE && drain.bytes > 0;
    fprintf(stderr, "{\"status\":\"%s\",\"phase\":\"%s\",\"root_pid\":%lu,\"native_machine\":%u,\"launch_error\":%lu,"
        "\"initial_columns\":96,\"initial_rows\":28,\"resize_applied\":%s,\"resized_columns\":120,\"resized_rows\":40,"
        "\"child_exit_code\":%lu,\"active_processes\":%lu,\"total_processes\":%lu,\"output_bytes\":%lu,\"drain_error\":%lu}\n",
        ok ? "pass" : "failed", phase, child.dwProcessId, (unsigned int)native_machine, launch_error, did_resize ? "true" : "false",
        code, accounting.ActiveProcesses, accounting.TotalProcesses, drain.bytes, drain.error);
    return ok ? 0 : 2;
}
