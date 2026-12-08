//! The title's imports from system DLLs, and who serves each one: the
//! census this lot was asked for, kept as a test so an export that goes
//! missing shows up.
//!
//! Generated 2026-12-05, read-only, from the import and delay-import
//! directories of `the game's executable` and of the DLLs it ships
//! (python `pefile`), then classified: an import that `sunset-hle` serves
//! (its `hle_export!` lists, in the DLLs its modules claim) is `Hle`;
//! otherwise it falls to the host (`HostPolicy` allows every DLL listed here)
//! and so to the lots' guest lists: `Host` (this crate), `Rt` (threads,
//! waits, time, exceptions, modules), `Mem` (memory, heaps), `Gfx` (windows
//! and messages), `Core` (`CloseHandle`, `DuplicateHandle`: `sunset-linux-core`'s;
//! `CloseHandle`'s win64 entry is listed by this crate, `files.rs`).
//! `Missing` is served by nobody.
//!
//! [`TITLE`] holds the imports of what the title loads: the executable, its
//! DLLs that no `sunset-hle` module claims (`Bink2Scarlett`,
//! `libHttpClient.GDK`, the AMD upscaler and its loader, `XboxBvhBuilder`)
//! and the C++ runtime it ships (`msvcp140`, `vcruntime140`,
//! `vcruntime140_1`: there is no host copy on Linux). The imports of those
//! DLLs from each other, and of the console's DLLs (`xmem.dll`,
//! `d3d12_xs.dll`, ...: all `sunset-hle`'s), are not system imports and not
//! listed. [`UNLOADED`] holds what only the shipped DLLs that are never loaded
//! import (`concrt140`, `vccorlib140`, `vcomp140`, the `msvcp140_*` extras,
//! `XCurl`, which `sunset-hle`'s `xcurl` module replaces).
//!
//! Loaded: 531 system imports. Host 333 (Media Foundation's six included:
//! `crate::media`), Rt 102, Hle 84, Gfx 6, Mem 4, Core 2, Missing none.
//! Never loaded: 125 more; their 23 missing ones are WinRT (`vccorlib140`).

/// Who serves an import.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum By {
    Hle,
    Host,
    Rt,
    Mem,
    Gfx,
    Core,
    Missing,
}

use By::*;

pub(crate) const TITLE: &[(&str, By, &str)] = &[
    ("advapi32.dll", Hle, "RegCloseKey RegOpenKeyExW RegOpenKeyW RegQueryValueExW"),
    ("advapi32.dll", Host, "EventRegister EventSetInformation EventUnregister EventWriteTransfer"),
    ("api-ms-win-core-com-l1-1-0.dll", Host, "CoCreateGuid CoCreateInstance CoInitializeEx CoTaskMemFree CoUninitialize PropVariantClear StringFromGUID2"),
    ("api-ms-win-core-datetime-l1-1-1.dll", Host, "GetDateFormatEx GetTimeFormatEx"),
    ("api-ms-win-core-debug-l1-1-0.dll", Hle, "OutputDebugStringA OutputDebugStringW"),
    ("api-ms-win-core-debug-l1-1-0.dll", Rt, "DebugBreak IsDebuggerPresent"),
    ("api-ms-win-core-errorhandling-l1-1-0.dll", Hle, "SetUnhandledExceptionFilter"),
    ("api-ms-win-core-errorhandling-l1-1-0.dll", Host, "GetLastError SetLastError"),
    ("api-ms-win-core-errorhandling-l1-1-0.dll", Rt, "RaiseException UnhandledExceptionFilter"),
    ("api-ms-win-core-errorhandling-l1-1-1.dll", Rt, "AddVectoredExceptionHandler RemoveVectoredExceptionHandler"),
    ("api-ms-win-core-fibers-l1-1-0.dll", Rt, "FlsAlloc FlsFree FlsGetValue FlsSetValue"),
    ("api-ms-win-core-file-l1-1-0.dll", Hle, "CreateDirectoryW CreateFileW DeleteFileW FindFirstFileExW FindFirstFileW GetDiskFreeSpaceExW GetFileAttributesA GetFileAttributesExW GetFileAttributesW ReadFile RemoveDirectoryW SetFileAttributesW"),
    ("api-ms-win-core-file-l1-1-0.dll", Host, "FileTimeToLocalFileTime FindClose FindNextFileW FlushFileBuffers GetFileInformationByHandle GetFileSizeEx GetFileTime LocalFileTimeToFileTime SetEndOfFile SetFilePointerEx SetFileTime WriteFile"),
    ("api-ms-win-core-file-l1-2-0.dll", Hle, "CreateFile2"),
    ("api-ms-win-core-file-l1-2-0.dll", Host, "GetTempPathW"),
    ("api-ms-win-core-file-l2-1-0.dll", Hle, "CopyFile2 MoveFileExW"),
    ("api-ms-win-core-file-l2-1-0.dll", Host, "CreateHardLinkW CreateSymbolicLinkW"),
    ("api-ms-win-core-handle-l1-1-0.dll", Core, "CloseHandle"),
    ("api-ms-win-core-heap-l2-1-0.dll", Mem, "LocalFree"),
    ("api-ms-win-core-interlocked-l1-1-0.dll", Rt, "InitializeSListHead InterlockedFlushSList InterlockedPushEntrySList"),
    ("api-ms-win-core-libraryloader-l1-2-0.dll", Hle, "DisableThreadLibraryCalls FreeLibrary GetModuleFileNameA GetModuleFileNameW GetModuleHandleA GetModuleHandleExW GetModuleHandleW GetProcAddress LoadLibraryExA LoadLibraryExW"),
    ("api-ms-win-core-libraryloader-l1-2-1.dll", Hle, "LoadLibraryA LoadLibraryW"),
    ("api-ms-win-core-localization-l1-2-0.dll", Host, "FormatMessageA FormatMessageW GetCPInfo GetLocaleInfoEx GetUserDefaultLocaleName LCMapStringEx LocaleNameToLCID"),
    ("api-ms-win-core-localization-l1-2-3.dll", Host, "GetUserDefaultGeoName"),
    ("api-ms-win-core-memory-l1-1-0.dll", Hle, "VirtualFree"),
    ("api-ms-win-core-memory-l1-1-0.dll", Mem, "VirtualAlloc VirtualQueryEx"),
    ("api-ms-win-core-namedpipe-l1-1-0.dll", Host, "SetNamedPipeHandleState WaitNamedPipeW"),
    ("api-ms-win-core-processenvironment-l1-1-0.dll", Hle, "GetCommandLineA"),
    ("api-ms-win-core-processenvironment-l1-1-0.dll", Host, "GetEnvironmentVariableA SetEnvironmentVariableA"),
    ("api-ms-win-core-processthreads-l1-1-0.dll", Hle, "SetThreadPriority TerminateProcess"),
    ("api-ms-win-core-processthreads-l1-1-0.dll", Host, "GetCurrentProcess GetCurrentProcessId GetProcessId GetStartupInfoW"),
    ("api-ms-win-core-processthreads-l1-1-0.dll", Rt, "CreateThread GetCurrentThread GetCurrentThreadId GetExitCodeThread GetThreadPriority OpenThread ResumeThread SuspendThread SwitchToThread"),
    ("api-ms-win-core-processthreads-l1-1-1.dll", Host, "IsProcessorFeaturePresent"),
    ("api-ms-win-core-processthreads-l1-1-1.dll", Rt, "GetCurrentThreadStackLimits SetThreadIdealProcessorEx"),
    ("api-ms-win-core-processthreads-l1-1-2.dll", Host, "SetProcessPriorityBoost"),
    ("api-ms-win-core-processtopology-l1-1-0.dll", Hle, "SetThreadGroupAffinity"),
    ("api-ms-win-core-processtopology-l1-1-0.dll", Rt, "GetThreadGroupAffinity"),
    ("api-ms-win-core-processtopology-obsolete-l1-1-0.dll", Rt, "SetThreadAffinityMask"),
    ("api-ms-win-core-profile-l1-1-0.dll", Rt, "QueryPerformanceCounter QueryPerformanceFrequency"),
    ("api-ms-win-core-psm-appnotify-l1-1-0.dll", Hle, "RegisterAppStateChangeNotification UnregisterAppStateChangeNotification"),
    ("api-ms-win-core-psm-appnotify-l1-1-1.dll", Hle, "RegisterAppConstrainedChangeNotification UnregisterAppConstrainedChangeNotification"),
    ("api-ms-win-core-rtlsupport-l1-1-0.dll", Rt, "RtlCaptureContext RtlCaptureStackBackTrace RtlLookupFunctionEntry RtlPcToFileHeader RtlUnwind RtlUnwindEx RtlVirtualUnwind"),
    ("api-ms-win-core-string-l1-1-0.dll", Host, "CompareStringEx GetStringTypeW MultiByteToWideChar WideCharToMultiByte"),
    ("api-ms-win-core-string-obsolete-l1-1-0.dll", Host, "lstrcmpW"),
    ("api-ms-win-core-synch-l1-1-0.dll", Rt, "AcquireSRWLockExclusive CreateEventA CreateEventW CreateMutexA CreateSemaphoreExW DeleteCriticalSection EnterCriticalSection InitializeCriticalSection InitializeCriticalSectionAndSpinCount InitializeCriticalSectionEx InitializeSRWLock LeaveCriticalSection ReleaseMutex ReleaseSRWLockExclusive ReleaseSemaphore ResetEvent SetEvent TryAcquireSRWLockExclusive TryEnterCriticalSection WaitForSingleObject WaitForSingleObjectEx"),
    ("api-ms-win-core-synch-l1-2-0.dll", Rt, "InitOnceExecuteOnce InitializeConditionVariable Sleep SleepConditionVariableCS SleepConditionVariableSRW WakeAllConditionVariable WakeConditionVariable"),
    ("api-ms-win-core-synch-l1-2-1.dll", Rt, "CreateSemaphoreW WaitForMultipleObjects"),
    ("api-ms-win-core-sysinfo-l1-1-0.dll", Hle, "GlobalMemoryStatusEx"),
    ("api-ms-win-core-sysinfo-l1-1-0.dll", Host, "GetLocalTime GetLogicalProcessorInformation GetSystemTime"),
    ("api-ms-win-core-sysinfo-l1-1-0.dll", Rt, "GetSystemTimeAsFileTime GetTickCount64"),
    ("api-ms-win-core-sysinfo-l1-2-0.dll", Host, "GetNativeSystemInfo"),
    ("api-ms-win-core-sysinfo-l1-2-0.dll", Rt, "GetSystemTimePreciseAsFileTime"),
    ("api-ms-win-core-threadpool-l1-2-0.dll", Rt, "CloseThreadpoolWork CreateThreadpoolWork FreeLibraryWhenCallbackReturns SubmitThreadpoolWork"),
    ("api-ms-win-core-timezone-l1-1-0.dll", Host, "FileTimeToSystemTime SystemTimeToFileTime"),
    ("api-ms-win-core-util-l1-1-0.dll", Host, "DecodePointer EncodePointer"),
    ("api-ms-win-core-windowserrorreporting-l1-1-0.dll", Hle, "WerRegisterFile"),
    ("api-ms-win-crt-convert-l1-1-0.dll", Host, "_itoa _strtoi64 _strtoui64 _wtoi atof atoi atol atoll btowc strtod strtof strtol strtoll strtoul strtoull wcstombs wcstombs_s wcstoull"),
    ("api-ms-win-crt-environment-l1-1-0.dll", Host, "_putenv_s _wgetcwd"),
    ("api-ms-win-crt-filesystem-l1-1-0.dll", Hle, "_wstat64 remove"),
    ("api-ms-win-crt-filesystem-l1-1-0.dll", Host, "_lock_file _unlock_file _wchdir _wremove _wrename _wrmdir"),
    ("api-ms-win-crt-heap-l1-1-0.dll", Host, "_callnewh _set_new_mode calloc free malloc realloc"),
    ("api-ms-win-crt-locale-l1-1-0.dll", Host, "___lc_codepage_func ___lc_collate_cp_func ___lc_locale_name_func ___mb_cur_max_func __pctype_func _configthreadlocale _lock_locales _unlock_locales localeconv setlocale"),
    ("api-ms-win-crt-math-l1-1-0.dll", Host, "__setusermatherr _dsign _dtest _fdsign _fdtest _isnan _ldsign acos acosf asin asinf atan atan2 atan2f atanf cbrtf ceilf cos cosf erff exp exp2 exp2f expf fmod fmodf frexp ldexp log log10f log2 log2f logf lroundf modf modff nextafterf nexttowardf pow powf remainderf sin sinf sinhf tan tanf"),
    ("api-ms-win-crt-runtime-l1-1-0.dll", Hle, "__p___argc __p___argv _invalid_parameter_noinfo_noreturn abort exit terminate"),
    ("api-ms-win-crt-runtime-l1-1-0.dll", Host, "_beginthreadex _c_exit _cexit _configure_narrow_argv _crt_at_quick_exit _crt_atexit _endthreadex _errno _execute_onexit_table _exit _get_errno _get_narrow_winmain_command_line _initialize_narrow_environment _initialize_onexit_table _initterm _initterm_e _invalid_parameter_noinfo _invoke_watson _register_onexit_function _register_thread_local_exe_atexit_callback _seh_filter_dll _seh_filter_exe _set_app_type _set_errno _set_invalid_parameter_handler _set_new_handler _wassert strerror"),
    ("api-ms-win-crt-stdio-l1-1-0.dll", Hle, "_open _wfopen _wfsopen _wopen fopen fread"),
    ("api-ms-win-crt-stdio-l1-1-0.dll", Host, "__acrt_iob_func __p__commode __stdio_common_vfprintf __stdio_common_vfwprintf __stdio_common_vsnprintf_s __stdio_common_vsnwprintf_s __stdio_common_vsprintf __stdio_common_vsprintf_s __stdio_common_vsscanf __stdio_common_vswprintf __stdio_common_vswprintf_s __stdio_common_vswscanf _close _fseeki64 _fsopen _ftelli64 _get_stream_buffer_pointers _lseeki64 _read _set_fmode _write fclose ferror fflush fgetc fgetpos fgetwc fputc fputs fputwc fseek fsetpos ftell fwrite rewind setvbuf ungetc ungetwc"),
    ("api-ms-win-crt-string-l1-1-0.dll", Host, "__strncnt _stricmp _strnicmp _wcsdup _wcsicoll _wcsnicmp isalnum isalpha isdigit islower isspace isupper iswalnum iswdigit iswspace iswxdigit isxdigit strcat strcat_s strcmp strcpy strcpy_s strcspn strlen strncat strncmp strncpy strncpy_s strpbrk strtok strtok_s tolower toupper wcscat_s wcscmp wcscoll wcscpy_s wcslen wcsncpy wcsnlen wcstok_s"),
    ("api-ms-win-crt-time-l1-1-0.dll", Host, "_Getdays _Getmonths _Gettnames _Strftime _W_Getdays _W_Getmonths _W_Gettnames _Wcsftime _difftime64 _ftime64 _gmtime64 _gmtime64_s _localtime64_s _mkgmtime64 _mktime64 _time64 strftime"),
    ("api-ms-win-crt-utility-l1-1-0.dll", Host, "bsearch qsort rand rand_s srand"),
    ("bcrypt.dll", Host, "BCryptCloseAlgorithmProvider BCryptGenRandom BCryptOpenAlgorithmProvider"),
    ("crypt32.dll", Host, "CertCloseStore CertFindChainInStore CertFreeCertificateChain CertOpenSystemStoreW"),
    ("ext-ms-win-rtcore-ntuser-message-ansi-l1-1-0.dll", Gfx, "DispatchMessageA PeekMessageA"),
    ("ext-ms-win-rtcore-ntuser-message-l1-1-0.dll", Gfx, "TranslateMessage"),
    ("ext-ms-win-rtcore-ntuser-window-ansi-l1-1-0.dll", Gfx, "DefWindowProcA RegisterClassExA"),
    ("ext-ms-win-rtcore-ntuser-window-ansi-l1-1-0.dll", Hle, "CreateWindowExA"),
    ("ext-ms-win-rtcore-ntuser-window-l1-1-0.dll", Gfx, "ShowWindow"),
    ("kernel32.dll", Core, "CloseHandle"),
    ("kernel32.dll", Hle, "CreateFileA CreateFileW DisableThreadLibraryCalls FreeLibrary GetFileAttributesW GetModuleFileNameW GetModuleHandleW GetProcAddress LoadLibraryExA LoadLibraryExW LoadLibraryW OutputDebugStringA ReadFile SetUnhandledExceptionFilter TerminateProcess"),
    ("kernel32.dll", Host, "GetCurrentProcess GetCurrentProcessId GetLastError GetStartupInfoW IsProcessorFeaturePresent MultiByteToWideChar SetFilePointer WideCharToMultiByte WriteFile"),
    ("kernel32.dll", Mem, "GlobalFree"),
    ("kernel32.dll", Rt, "AcquireSRWLockExclusive CallbackMayRunLong CloseThreadpoolTimer CloseThreadpoolWork CreateEventW CreateThreadpoolTimer CreateThreadpoolWork DeleteCriticalSection DisassociateCurrentThreadFromCallback EnterCriticalSection GetCurrentThreadId GetSystemTimeAsFileTime InitializeCriticalSection InitializeSListHead IsDebuggerPresent LeaveCriticalSection QueryPerformanceCounter ReleaseSRWLockExclusive RtlCaptureContext RtlLookupFunctionEntry RtlVirtualUnwind SetEvent SetThreadpoolTimer SleepConditionVariableSRW SubmitThreadpoolWork UnhandledExceptionFilter WaitForSingleObject WaitForThreadpoolTimerCallbacks WaitForThreadpoolWorkCallbacks WakeAllConditionVariable"),
    ("mfplat.dll", Hle, "MFCreateSourceResolver"),
    ("mfplat.dll", Host, "MFCreateAttributes MFCreateMediaType MFGetSystemTime MFShutdown MFStartup"),
    ("mfreadwrite.dll", Host, "MFCreateSourceReaderFromMediaSource"),
    ("winhttp.dll", Hle, "WinHttpConnect WinHttpOpen WinHttpSetOption"),
    ("winhttp.dll", Host, "WinHttpAddRequestHeaders WinHttpCloseHandle WinHttpCrackUrl WinHttpOpenRequest WinHttpQueryDataAvailable WinHttpQueryHeaders WinHttpQueryOption WinHttpReadData WinHttpReceiveResponse WinHttpSendRequest WinHttpSetStatusCallback WinHttpSetTimeouts WinHttpWriteData"),
    ("ws2_32.dll", Hle, "bind connect getaddrinfo gethostbyname sendto"),
    ("ws2_32.dll", Host, "WSAGetLastError WSAStartup __WSAFDIsSet accept closesocket freeaddrinfo gethostname getsockname getsockopt htons inet_addr ioctlsocket listen recv recvfrom select send setsockopt shutdown socket"),
];

pub(crate) const UNLOADED: &[(&str, By, &str)] = &[
    ("api-ms-win-core-com-l1-1-0.dll", Host, "CoAddRefServerProcess CoCreateFreeThreadedMarshaler CoGetApartmentType CoGetContextToken CoGetInterfaceAndReleaseStream CoGetObjectContext CoMarshalInterThreadInterfaceInStream CoReleaseServerProcess CoTaskMemAlloc"),
    ("api-ms-win-core-console-l1-1-0.dll", Host, "WriteConsoleW"),
    ("api-ms-win-core-console-l2-1-0.dll", Host, "GetConsoleScreenBufferInfo"),
    ("api-ms-win-core-console-l3-2-0.dll", Host, "GetConsoleWindow"),
    ("api-ms-win-core-errorhandling-l1-1-2.dll", Rt, "RaiseFailFastException"),
    ("api-ms-win-core-handle-l1-1-0.dll", Core, "DuplicateHandle"),
    ("api-ms-win-core-heap-l1-1-0.dll", Mem, "GetProcessHeap HeapAlloc HeapFree HeapReAlloc"),
    ("api-ms-win-core-heap-l2-1-0.dll", Mem, "LocalAlloc"),
    ("api-ms-win-core-interlocked-l1-1-0.dll", Rt, "InterlockedPopEntrySList QueryDepthSList"),
    ("api-ms-win-core-libraryloader-l1-2-0.dll", Rt, "FindResourceExW LoadResource"),
    ("api-ms-win-core-localization-obsolete-l1-2-0.dll", Host, "GetUserDefaultUILanguage"),
    ("api-ms-win-core-processenvironment-l1-1-0.dll", Host, "GetEnvironmentVariableW GetStdHandle"),
    ("api-ms-win-core-processthreads-l1-1-0.dll", Hle, "ExitProcess"),
    ("api-ms-win-core-processthreads-l1-1-0.dll", Rt, "CreateRemoteThreadEx DeleteProcThreadAttributeList FlushProcessWriteBuffers InitializeProcThreadAttributeList TlsAlloc TlsFree TlsGetValue TlsSetValue UpdateProcThreadAttribute"),
    ("api-ms-win-core-registry-l1-1-0.dll", Hle, "RegCloseKey RegOpenKeyExW RegQueryValueExW"),
    ("api-ms-win-core-registry-l2-1-0.dll", Hle, "RegOpenKeyW"),
    ("api-ms-win-core-string-l1-1-0.dll", Host, "GetStringTypeExW"),
    ("api-ms-win-core-string-obsolete-l1-1-0.dll", Host, "lstrcmpiW lstrlenW"),
    ("api-ms-win-core-synch-l1-1-0.dll", Rt, "AcquireSRWLockShared CreateEventExW CreateMutexW ReleaseSRWLockShared TryAcquireSRWLockShared WaitForMultipleObjectsEx"),
    ("api-ms-win-core-synch-l1-2-0.dll", Rt, "WaitOnAddress WakeByAddressAll WakeByAddressSingle"),
    ("api-ms-win-core-sysinfo-l1-1-0.dll", Host, "GetLogicalProcessorInformationEx"),
    ("api-ms-win-core-sysinfo-l1-1-0.dll", Rt, "GetSystemTimeAdjustment GetTickCount"),
    ("api-ms-win-core-threadpool-l1-2-0.dll", Rt, "CallbackMayRunLong CloseThreadpoolTimer CloseThreadpoolWait CreateThreadpoolTimer CreateThreadpoolWait DisassociateCurrentThreadFromCallback SetThreadpoolTimer SetThreadpoolWait WaitForThreadpoolTimerCallbacks WaitForThreadpoolWaitCallbacks WaitForThreadpoolWorkCallbacks"),
    ("api-ms-win-core-threadpool-legacy-l1-1-0.dll", Rt, "QueueUserWorkItem"),
    ("api-ms-win-core-winrt-error-l1-1-0.dll", Missing, "GetRestrictedErrorInfo RoOriginateError RoTransformError SetRestrictedErrorInfo"),
    ("api-ms-win-core-winrt-l1-1-0.dll", Missing, "RoGetActivationFactory RoGetApartmentIdentifier RoInitialize RoRegisterActivationFactories RoRegisterForApartmentShutdown RoRevokeActivationFactories RoUninitialize RoUnregisterForApartmentShutdown"),
    ("api-ms-win-core-winrt-string-l1-1-0.dll", Missing, "WindowsCompareStringOrdinal WindowsCreateString WindowsCreateStringReference WindowsDeleteString WindowsDuplicateString WindowsGetStringLen WindowsGetStringRawBuffer WindowsIsStringEmpty WindowsStringHasEmbeddedNull"),
    ("api-ms-win-crt-convert-l1-1-0.dll", Host, "_itow_s wcstoul"),
    ("api-ms-win-crt-heap-l1-1-0.dll", Host, "_aligned_free _aligned_malloc _aligned_offset_malloc _calloc_base _free_base"),
    ("api-ms-win-crt-math-l1-1-0.dll", Host, "ceil cosh expm1 floor log1p sinh sqrt sqrtf"),
    ("api-ms-win-crt-runtime-l1-1-0.dll", Host, "__p___wargv _configure_wide_argv"),
    ("api-ms-win-crt-string-l1-1-0.dll", Host, "strspn wcsncat_s wcsncmp wcsncpy_s"),
    ("api-ms-win-eventing-classicprovider-l1-1-0.dll", Host, "GetTraceEnableFlags GetTraceEnableLevel GetTraceLoggerHandle RegisterTraceGuidsW TraceMessage UnregisterTraceGuids"),
    ("api-ms-win-eventing-provider-l1-1-0.dll", Host, "EventRegister EventSetInformation EventUnregister EventWriteTransfer"),
    ("crypt32.dll", Host, "CertFindCertificateInStore CertFreeCertificateContext CertOpenStore CryptStringToBinaryW"),
    ("oleaut32.dll", Missing, "SysAllocStringLen SysFreeString"),
];

/// The host functions `sunset-hle` looks up by name (`files::host!`,
/// `host::function`): on Linux the lots' guest lists answer them, and a
/// miss panics (`"the host lacks ..."`). Those of this lot's DLLs; the rest
/// are `mfplat.dll` (`MFStartup`, `MFCreateFile`, `MFEndCreateFile`,
/// `MFCreateSourceResolver`), `xaudio2_9.dll` (`XAudio2Create`) and
/// `msvcp140.dll` (`_Fiopen`, the title's own copy).
pub(crate) const HLE_HOST: &[(&str, &str)] = &[
    ("advapi32.dll", "RegCloseKey RegOpenKeyExW RegOpenKeyW RegQueryValueExW"),
    ("kernel32.dll", "CloseHandle CopyFile2 CopyFileExW CopyFileW CreateDirectoryExW CreateDirectoryW CreateFile2 CreateFileA CreateFileW DeleteFileA DeleteFileW FindFirstFileA FindFirstFileExA FindFirstFileExW FindFirstFileW GetDiskFreeSpaceA GetDiskFreeSpaceExW GetDiskFreeSpaceW GetDriveTypeA GetDriveTypeW GetFileAttributesA GetFileAttributesExW GetFileAttributesW GetOverlappedResult GetTempFileNameW GetVolumeInformationA GetVolumeInformationW GetVolumePathNameA GetVolumePathNameW MoveFileExW MoveFileW ReadFile RemoveDirectoryW ReplaceFileW SearchPathA SearchPathW SetCurrentDirectoryA SetCurrentDirectoryW SetFileAttributesW WerRegisterFile WerUnregisterFile"),
    ("ole32.dll", "CoIncrementMTAUsage"),
    ("shlwapi.dll", "PathCreateFromUrlW"),
    ("ucrtbase.dll", "_close fclose fopen fopen_s fread _open remove _stat64i32 _wchmod _wfopen _wfopen_s _wfsopen _wopen _wremove _wstat64 _wstat64i32 _wutime64"),
    ("winhttp.dll", "WinHttpCloseHandle WinHttpConnect WinHttpOpen WinHttpSetOption"),
    ("ws2_32.dll", "bind closesocket connect getaddrinfo GetAddrInfoExA GetAddrInfoExW GetAddrInfoW gethostbyaddr gethostbyname getnameinfo GetNameInfoW getsockname getsockopt listen sendto setsockopt socket WSAAsyncGetHostByAddr WSAAsyncGetHostByName WSAConnect WSAConnectByList WSAConnectByNameA WSAConnectByNameW WSAGetLastError WSAIoctl WSAJoinLeaf WSASendMsg WSASendTo WSASetLastError"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_host_function_sunset_hle_asks_for_is_served() {
        let missing: Vec<String> = HLE_HOST
            .iter()
            .flat_map(|&(dll, names)| names.split(' ').map(move |n| (dll, n)))
            .filter(|&(dll, name)| !served_here(dll, name))
            .map(|(dll, name)| format!("{dll}!{name}"))
            .collect();
        assert!(missing.is_empty(), "sunset-hle would panic on: {missing:?}");
    }

    fn served_here(dll: &str, name: &str) -> bool {
        crate::guest_exports().iter().any(|&(pattern, export, _)| {
            export == name
                && match pattern.strip_suffix('*') {
                    Some(prefix) => dll.starts_with(prefix),
                    None => dll == pattern,
                }
        })
    }

    #[test]
    fn every_import_classified_as_ours_is_served() {
        let mut missing = Vec::new();
        for &(dll, by, names) in TITLE.iter().chain(UNLOADED) {
            for name in names.split(' ').filter(|_| by == Host) {
                if !served_here(dll, name) {
                    missing.push(format!("{dll}!{name}"));
                }
            }
        }
        assert!(missing.is_empty(), "classified Host but not exported: {missing:?}");
    }

    #[test]
    fn what_nobody_serves_is_only_unloaded_winrt() {
        let missing: Vec<&str> = TITLE.iter().filter(|e| e.1 == Missing).map(|e| e.0).collect();
        assert!(missing.is_empty(), "{missing:?}");
        let unloaded: Vec<&str> = UNLOADED.iter().filter(|e| e.1 == Missing).map(|e| e.0).collect();
        assert!(unloaded.iter().all(|d| d.contains("winrt") || *d == "oleaut32.dll"), "{unloaded:?}");
    }

    #[test]
    fn the_counts_are_the_census() {
        let count = |by: By| TITLE.iter().filter(|e| e.1 == by).map(|e| e.2.split(' ').count()).sum::<usize>();
        assert_eq!([count(Host), count(Rt), count(Hle), count(Gfx), count(Mem), count(Core), count(Missing)], [333, 102, 84, 6, 4, 2, 0]);
    }

    /// Prints every guest export as `pattern name`, for the census script
    /// (`SUNSET_EXPORTS=<file>`).
    #[test]
    #[ignore = "a census tool, not a check"]
    fn dump_guest_exports() {
        let Some(path) = std::env::var_os("SUNSET_EXPORTS") else { return };
        let text: String = crate::guest_exports().iter().map(|(p, n, _)| format!("{p} {n}\n")).collect();
        std::fs::write(path, text).unwrap();
    }
}
