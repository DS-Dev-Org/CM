#include "../../crates/cm/native/windows-loader.c"

int wmain(int argc, wchar_t **argv) {
    if (argc != 2) return 2;
    const wchar_t *leaf = wcsrchr(argv[1], L'\\');
    if (!leaf || (wcscmp(leaf + 1, L"work") && wcscmp(leaf + 1, L"ordinary-work"))) return 2;

    CmWindowsPin *parent = cm_windows_directory_open(argv[1]);
    if (!parent) {
        printf("{\"parent_open_error\":%lu}\n", GetLastError());
        return 0;
    }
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
    printf("{\"parent_open_error\":0,\"storage_error\":%lu,\"system_module\":%d,"
           "\"created\":%d,\"create_error\":%lu,\"sync_attempted\":%d,\"sync_error\":%lu}\n",
           storage_error, system_module, created, create_error, sync_attempted, sync_error);
    if (directory) cm_windows_pin_free(directory);
    cm_windows_pin_free(parent);
    return 0;
}
