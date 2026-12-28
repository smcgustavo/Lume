/// Zero-dependency Windows helpers for process-tree RAM (Private Working Set —
/// matching Windows Task Manager's default "Memory" column — across Lume and any
/// spawned WebView2 child processes) and primary monitor refresh rate.
#[cfg(windows)]
pub fn current_process_ram_mb() -> Option<f64> {
    use std::collections::HashSet;

    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    const INVALID_HANDLE_VALUE: isize = -1;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

    #[repr(C)]
    #[allow(non_snake_case)]
    struct ProcessMemoryCountersEx {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
        private_usage: usize,
    }

    #[repr(C)]
    #[allow(non_snake_case)]
    struct ProcessMemoryCountersEx2 {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
        private_usage: usize,
        private_working_set_size: usize,
        shared_commit_usage: u64,
    }

    #[repr(C)]
    #[allow(non_snake_case)]
    struct ProcessEntry32W {
        dwSize: u32,
        cntUsage: u32,
        th32ProcessID: u32,
        th32DefaultHeapID: usize,
        th32ModuleID: u32,
        cntThreads: u32,
        th32ParentProcessID: u32,
        pcPriClassBase: i32,
        dwFlags: u32,
        szExeFile: [u16; 260],
    }

    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn GetCurrentProcessId() -> u32;
        fn OpenProcess(dwDesiredAccess: u32, bInheritHandle: i32, dwProcessId: u32) -> isize;
        fn CloseHandle(hObject: isize) -> i32;
        fn CreateToolhelp32Snapshot(dwFlags: u32, th32ProcessID: u32) -> isize;
        fn Process32FirstW(hSnapshot: isize, lppe: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(hSnapshot: isize, lppe: *mut ProcessEntry32W) -> i32;
        fn K32GetProcessMemoryInfo(
            process: isize,
            ppsmem_counters: *mut ProcessMemoryCountersEx,
            cb: u32,
        ) -> i32;
    }

    fn process_private_working_set_bytes(handle: isize) -> Option<usize> {
        // First try `PROCESS_MEMORY_COUNTERS_EX2` to read `PrivateWorkingSetSize`
        // (the exact metric Windows Task Manager shows in the default "Memory" column,
        // excluding reserved/paged-out commit that inflates Chromium/WebView2 numbers).
        let mut c2: ProcessMemoryCountersEx2 = unsafe { std::mem::zeroed() };
        c2.cb = std::mem::size_of::<ProcessMemoryCountersEx2>() as u32;
        let ok2 = unsafe {
            K32GetProcessMemoryInfo(
                handle,
                (&mut c2 as *mut ProcessMemoryCountersEx2).cast::<ProcessMemoryCountersEx>(),
                c2.cb,
            )
        };
        if ok2 != 0 && c2.private_working_set_size > 0 {
            return Some(c2.private_working_set_size);
        }

        // Fallback for older Windows builds: use `WorkingSetSize` (resident RAM).
        let mut counters: ProcessMemoryCountersEx = unsafe { std::mem::zeroed() };
        counters.cb = std::mem::size_of::<ProcessMemoryCountersEx>() as u32;
        let ok = unsafe { K32GetProcessMemoryInfo(handle, &mut counters, counters.cb) };
        if ok != 0 {
            Some(counters.working_set_size)
        } else {
            None
        }
    }

    let self_bytes = process_private_working_set_bytes(unsafe { GetCurrentProcess() })?;
    let root_pid = unsafe { GetCurrentProcessId() };

    // Snapshot running processes so any helper/child processes spawned by Lume
    // (such as WebView2's `msedgewebview2.exe` tree) are included transparently.
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap == INVALID_HANDLE_VALUE || snap == 0 {
        return Some(self_bytes as f64 / (1024.0 * 1024.0));
    }

    let mut pairs: Vec<(u32, u32)> = Vec::with_capacity(256);
    let mut entry: ProcessEntry32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<ProcessEntry32W>() as u32;

    if unsafe { Process32FirstW(snap, &mut entry) } != 0 {
        loop {
            pairs.push((entry.th32ProcessID, entry.th32ParentProcessID));
            if unsafe { Process32NextW(snap, &mut entry) } == 0 {
                break;
            }
        }
    }
    unsafe { CloseHandle(snap) };

    let mut tree_pids: HashSet<u32> = HashSet::new();
    tree_pids.insert(root_pid);
    loop {
        let mut added = false;
        for &(pid, ppid) in &pairs {
            if pid != 0 && tree_pids.contains(&ppid) && !tree_pids.contains(&pid) {
                tree_pids.insert(pid);
                added = true;
            }
        }
        if !added {
            break;
        }
    }

    let mut total_bytes = self_bytes;
    for pid in tree_pids {
        if pid == root_pid {
            continue;
        }
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if h != 0 {
            if let Some(b) = process_private_working_set_bytes(h) {
                total_bytes = total_bytes.saturating_add(b);
            }
            unsafe { CloseHandle(h) };
        }
    }

    Some(total_bytes as f64 / (1024.0 * 1024.0))
}

/// Returns the primary monitor's refresh rate in Hz (clamped to 60..=360).
#[cfg(windows)]
pub fn primary_monitor_hz() -> u32 {
    const ENUM_CURRENT_SETTINGS: u32 = u32::MAX;

    #[repr(C)]
    #[allow(non_snake_case)]
    struct DevModeW {
        dmDeviceName: [u16; 32],
        dmSpecVersion: u16,
        dmDriverVersion: u16,
        dmSize: u16,
        dmDriverExtra: u16,
        dmFields: u32,
        union_bytes: [u8; 16],
        dmColor: i16,
        dmDuplex: i16,
        dmYResolution: i16,
        dmTTOption: i16,
        dmCollate: i16,
        dmFormName: [u16; 32],
        dmLogPixels: u16,
        dmBitsPerPel: u32,
        dmPelsWidth: u32,
        dmPelsHeight: u32,
        dmDisplayFlags: u32,
        dmDisplayFrequency: u32,
        dmICMMethod: u32,
        dmICMIntent: u32,
        dmMediaType: u32,
        dmDitherType: u32,
        dmReserved1: u32,
        dmReserved2: u32,
        dmPanningWidth: u32,
        dmPanningHeight: u32,
    }

    unsafe extern "system" {
        fn EnumDisplaySettingsW(
            lpszDeviceName: *const u16,
            iModeNum: u32,
            lpDevMode: *mut DevModeW,
        ) -> i32;
    }

    let mut dm: DevModeW = unsafe { std::mem::zeroed() };
    dm.dmSize = std::mem::size_of::<DevModeW>() as u16;
    let ok = unsafe { EnumDisplaySettingsW(std::ptr::null(), ENUM_CURRENT_SETTINGS, &mut dm) };
    if ok != 0 && dm.dmDisplayFrequency >= 30 {
        dm.dmDisplayFrequency.clamp(60, 360)
    } else {
        60
    }
}

#[cfg(not(windows))]
pub fn current_process_ram_mb() -> Option<f64> {
    None
}

#[cfg(not(windows))]
pub fn primary_monitor_hz() -> u32 {
    60
}
