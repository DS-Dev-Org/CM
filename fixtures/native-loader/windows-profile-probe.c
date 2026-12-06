#include "../../crates/cm/native/windows-loader.c"

static HANDLE open_directory_probe(const wchar_t *path) {
    return CreateFileW(path, GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE, NULL, OPEN_EXISTING,
        FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, NULL);
}

static DWORD final_name(HANDLE file, DWORD flags, const wchar_t *expected, int *matches) {
    wchar_t path[4096];
    DWORD length = GetFinalPathNameByHandleW(file, path, 4096, flags);
    *matches = length && length < 4096 && expected && !_wcsicmp(path, expected);
    return !length ? GetLastError() : length >= 4096 ? ERROR_INSUFFICIENT_BUFFER : ERROR_SUCCESS;
}

static void path_checks(const wchar_t *name) {
    wchar_t full[4096];
    DWORD full_length = GetFullPathNameW(name, 4096, full, NULL);
    int full_matches = full_length && full_length < 4096 && !_wcsicmp(full, name);
    HANDLE file = open_directory_probe(name);
    if (file == INVALID_HANDLE_VALUE) {
        printf("\"path_checks\":{\"open_error\":%lu,\"full_path_matches\":%d},", GetLastError(), full_matches);
        return;
    }
    CmWindowsPin pin = {0};
    pin.file = file;
    CmWindowsFileInformation info;
    DWORD information_error = cm_windows_file_information(&pin, &info) ? ERROR_SUCCESS : GetLastError();
    wchar_t dos[4096], device[4096], nt[4096], volume[] = {name[0], L':', L'\\', 0};
    int dos_matches, opened_matches, none_matches, nt_matches, ignored;
    int dos_length = swprintf_s(dos, 4096, L"\\\\?\\%ls", name);
    DWORD dos_error = final_name(file, VOLUME_NAME_DOS, dos_length > 0 ? dos : NULL, &dos_matches);
    DWORD opened_error = final_name(file, FILE_NAME_OPENED | VOLUME_NAME_DOS,
        dos_length > 0 ? dos : NULL, &opened_matches);
    DWORD guid_error = final_name(file, VOLUME_NAME_GUID, NULL, &ignored);
    DWORD none_error = final_name(file, VOLUME_NAME_NONE, name + 2, &none_matches);
    HANDLE root = open_directory_probe(volume);
    DWORD device_length = root == INVALID_HANDLE_VALUE ? 0 :
        GetFinalPathNameByHandleW(root, device, 4096, VOLUME_NAME_NT);
    DWORD root_error = !device_length ? GetLastError() :
        device_length >= 4096 ? ERROR_INSUFFICIENT_BUFFER : ERROR_SUCCESS;
    int nt_length = !root_error ? swprintf_s(nt, 4096, L"%ls%ls%ls", device,
        device[device_length - 1] == L'\\' ? L"" : L"\\", name + 3) : 0;
    DWORD nt_error = final_name(file, VOLUME_NAME_NT, nt_length > 0 ? nt : NULL, &nt_matches);
    if (root != INVALID_HANDLE_VALUE) CloseHandle(root);
    CloseHandle(file);
    printf("\"path_checks\":{\"open_error\":0,\"full_path_matches\":%d,\"file_information_error\":%lu,"
           "\"dos_error\":%lu,\"dos_matches\":%d,\"opened_dos_error\":%lu,\"opened_dos_matches\":%d,"
           "\"guid_error\":%lu,\"volume_relative_error\":%lu,\"volume_relative_matches\":%d,"
           "\"nt_root_error\":%lu,\"nt_error\":%lu,\"nt_matches_pinned_root\":%d},", full_matches,
           information_error, dos_error, dos_matches, opened_error, opened_matches, guid_error, none_error,
           none_matches, root_error, nt_error, nt_matches);
}

static DWORD file_pin_probe(const wchar_t *parent) {
    wchar_t path[4096];
    if (swprintf_s(path, 4096, L"%ls\\cm-profile-pin-probe", parent) < 0) return ERROR_BUFFER_OVERFLOW;
    HANDLE file = CreateFileW(path, GENERIC_WRITE, 0, NULL, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, NULL);
    if (file == INVALID_HANDLE_VALUE) return GetLastError();
    DWORD written = 0;
    DWORD error = WriteFile(file, "x", 1, &written, NULL) ? ERROR_SUCCESS : GetLastError();
    CloseHandle(file);
    if (error) return error;
    if (written != 1) return ERROR_WRITE_FAULT;
    CmWindowsPin pin;
    error = cm_windows_pin(&pin, path) ? ERROR_SUCCESS : GetLastError();
    cm_windows_unpin(&pin);
    return error;
}

static DWORD child_status(const CmWindowsPin *parent, const wchar_t *name, int directory) {
    CmWindowsPin *child = cm_windows_child_open(parent, name, directory);
    DWORD error = child ? ERROR_SUCCESS : GetLastError();
    if (child) cm_windows_pin_free(child);
    return error;
}

static DWORD generation_entries(const CmWindowsPin *store, DWORD *count) {
    CmWindowsPin *directory = cm_windows_child_open(store, L"generations", 1);
    if (!directory) return GetLastError();
    wchar_t pattern[4096];
    DWORD error = ERROR_BUFFER_OVERFLOW;
    if (swprintf_s(pattern, 4096, L"%ls\\*", directory->path) > 0) {
        WIN32_FIND_DATAW data;
        HANDLE find = FindFirstFileW(pattern, &data);
        error = find == INVALID_HANDLE_VALUE ? GetLastError() : ERROR_SUCCESS;
        if (find != INVALID_HANDLE_VALUE) {
            do {
                if (wcscmp(data.cFileName, L".") && wcscmp(data.cFileName, L"..")) ++*count;
            } while (*count < 32 && FindNextFileW(find, &data));
            FindClose(find);
        }
    }
    cm_windows_pin_free(directory);
    return error;
}

static void managed_progress(const CmWindowsPin *parent) {
    CmWindowsPin *home = cm_windows_child_open(parent, L"profile", 1);
    if (!home) {
        printf("\"managed_progress\":{\"home_error\":%lu},", GetLastError());
        return;
    }
    DWORD private_error = cm_windows_private_check(home) ? ERROR_SUCCESS : GetLastError();
    DWORD marker = child_status(home, L".cm-owner", 0);
    DWORD active = child_status(home, L"cm-profile.json", 0);
    DWORD inbox = child_status(home, L"mods", 1);
    CmWindowsPin *writer = cm_windows_lock_open(home, L".cm-write.lock", 0);
    DWORD writer_error = writer ? ERROR_SUCCESS : GetLastError();
    DWORD lock_error = ERROR_NOT_FOUND;
    if (writer) {
        OVERLAPPED range = {0};
        if (LockFileEx(writer->file, LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                        0, MAXDWORD, MAXDWORD, &range)) {
            lock_error = ERROR_SUCCESS;
            UnlockFileEx(writer->file, 0, MAXDWORD, MAXDWORD, &range);
        } else lock_error = GetLastError();
        cm_windows_pin_free(writer);
    }
    CmWindowsPin *store = cm_windows_child_open(home, L"store", 1);
    DWORD store_error = store ? ERROR_SUCCESS : GetLastError();
    DWORD objects = ERROR_PATH_NOT_FOUND, generations = ERROR_PATH_NOT_FOUND, entries = 0;
    if (store) {
        objects = child_status(store, L"objects", 1);
        generations = generation_entries(store, &entries);
        cm_windows_pin_free(store);
    }
    printf("\"managed_progress\":{\"home_error\":0,\"private_error\":%lu,\"owner_error\":%lu,"
           "\"writer_error\":%lu,\"lock_error\":%lu,\"store_error\":%lu,\"objects_error\":%lu,"
           "\"generations_error\":%lu,\"generation_entries\":%lu,\"inbox_error\":%lu,\"active_error\":%lu},",
           private_error, marker, writer_error, lock_error, store_error, objects, generations, entries, inbox, active);
    cm_windows_pin_free(home);
}

static void publication_probe(const CmWindowsPin *directory) {
    const wchar_t source[] = L"pending-generation", target[] = L"published-generation";
    static const unsigned char bytes[] = "generation-control";
    if (!cm_windows_private_write(directory, source, bytes, sizeof(bytes) - 1)) {
        printf("\"publication_probe\":{\"write_error\":%lu},", GetLastError());
        return;
    }
    CmWindowsPin *entry = cm_windows_child_open(directory, source, 0);
    CmWindowsFileInformation before = {0};
    int known = entry && cm_windows_file_information(entry, &before);
    DWORD identity_error = known ? ERROR_SUCCESS : GetLastError();
    if (entry) cm_windows_pin_free(entry);
    int published = cm_windows_private_publish(directory, source, target);
    DWORD publish_error = published == 1 ? ERROR_SUCCESS : GetLastError();
    entry = cm_windows_child_open(directory, target, 0);
    CmWindowsFileInformation after;
    int same = known && entry && cm_windows_file_information(entry, &after)
        && before.volume == after.volume && !memcmp(before.id, after.id, sizeof(before.id));
    if (entry) cm_windows_pin_free(entry);
    DWORD durable = cm_windows_directory_sync(directory, 1) ? ERROR_SUCCESS : GetLastError();
    printf("\"publication_probe\":{\"write_error\":0,\"identity_error\":%lu,\"publish_result\":%d,"
           "\"publish_error\":%lu,\"same_object\":%d,\"sync_error\":%lu},",
           identity_error, published, publish_error, same, durable);
}

int wmain(int argc, wchar_t **argv) {
    if (argc != 2) return 2;
    const wchar_t *leaf = wcsrchr(argv[1], L'\\');
    if (!leaf || (wcscmp(leaf + 1, L"work") && wcscmp(leaf + 1, L"ordinary-work"))) return 2;
    if (wcslen(argv[1]) < 4 || argv[1][1] != L':' || argv[1][2] != L'\\') return 2;
    printf("{");
    path_checks(argv[1]);

    CmWindowsPin *parent = cm_windows_directory_open(argv[1]);
    if (!parent) {
        printf("\"parent_open_error\":%lu}\n", GetLastError());
        return 0;
    }
    managed_progress(parent);
    size_t last = wcslen(parent->path) - 1;
    wchar_t saved = parent->path[last];
    parent->path[last] = saved == L'x' ? L'y' : L'x';
    int wrong_name_rejected = !cm_windows_final_name_matches(parent);
    parent->path[last] = saved;
    HANDLE drive = parent->parents[0];
    parent->parents[0] = parent->file;
    int wrong_root_rejected = !cm_windows_final_name_matches(parent);
    parent->parents[0] = drive;
    DWORD file_pin_error = file_pin_probe(argv[1]);
    DWORD storage_error = cm_windows_storage_directory(parent) ? ERROR_SUCCESS : GetLastError();
    HMODULE ntdll = GetModuleHandleW(L"ntdll.dll");
    int system_module = ntdll && cm_windows_system_module(ntdll);
    int created = 0;
    /* Split the existing home creation and parent sync to preserve each error. */
    CmWindowsPin *directory = cm_windows_owned_directory(parent, L"cm-private-profile-probe", 1, 0, &created);
    DWORD create_error = directory ? ERROR_SUCCESS : GetLastError();
    DWORD sync_error = ERROR_SUCCESS;
    int sync_attempted = directory != NULL;
    if (directory && !cm_windows_directory_sync(parent, 0)) sync_error = GetLastError();
    if (directory) publication_probe(directory);
    printf("\"parent_open_error\":0,\"storage_error\":%lu,\"system_module\":%d,"
           "\"file_pin_error\":%lu,\"wrong_name_rejected\":%d,\"wrong_root_rejected\":%d,"
           "\"created\":%d,\"create_error\":%lu,\"sync_attempted\":%d,\"sync_error\":%lu}\n",
           storage_error, system_module, file_pin_error, wrong_name_rejected, wrong_root_rejected,
           created, create_error, sync_attempted, sync_error);
    if (directory) cm_windows_pin_free(directory);
    cm_windows_pin_free(parent);
    return 0;
}
