use super::*;
use std::time::Instant;
use windows::Win32::{
    Media::Audio::*,
    NetworkManagement::IpHelper::*,
    System::{Com::*, Diagnostics::ToolHelp::*, ProcessStatus::*, Threading::*},
};
pub(super) fn tools(q: &str) -> Vec<Row> {
    let mut out = vec![];
    for (title, action) in [
        (crate::lang::t("Аудио · громкость приложений","Audio · app volume"), Action::Query(":audio ")),
        (
            crate::lang::t("Микшер и устройства Windows","Windows mixer and devices"),
            Action::Web("ms-settings:apps-volume".into()),
        ),
        (crate::lang::t("Аудиоустройства","Audio devices"), Action::Web("ms-settings:sound".into())),
        (crate::lang::t("Сеть · график и скорость","Network · graph and speed"), Action::Query(":net")),
        (
            crate::lang::t("Сеть · трафик приложений в мониторе ресурсов","Network · app traffic in Resource Monitor"),
            Action::System("resmon.exe", ""),
        ),
        (crate::lang::t("Диспетчер · процессы по памяти","Tasks · processes by memory"), Action::Query(":tasks ")),
        (
            crate::lang::t("Управление автозагрузкой","Startup apps"),
            Action::Web("ms-settings:startupapps".into()),
        ),
        (
            crate::lang::t("Параметры мониторов","Display settings"),
            Action::Web("ms-settings:display".into()),
        ),
        (
            crate::lang::t("Экраны · расширить","Extend displays"),
            Action::System("DisplaySwitch.exe", "/extend"),
        ),
        (
            crate::lang::t("Экраны · дублировать","Duplicate displays"),
            Action::System("DisplaySwitch.exe", "/clone"),
        ),
        (
            crate::lang::t("Экраны · только основной","Primary display only"),
            Action::System("DisplaySwitch.exe", "/internal"),
        ),
        (
            crate::lang::t("Экраны · только внешний","External display only"),
            Action::System("DisplaySwitch.exe", "/external"),
        ),
        (
            crate::lang::t("Уведомления и режим «Не беспокоить»","Notifications and Do Not Disturb"),
            Action::Web("ms-settings:notifications".into()),
        ),
        (crate::lang::t("Переключатель окон","Window switcher"), Action::Query("@")),
    ] {
        if find::fuzzy(title, q) {
            out.push(Row(title.into(), action));
        }
    }
    out
}
pub(super) unsafe fn processes(q: &str) -> Vec<Row> {
    let mut rows = vec![];
    let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
        return vec![];
    };
    let mut p = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut ok = Process32FirstW(snap, &mut p);
    while ok.is_ok() {
        let pid = p.th32ProcessID;
        let exe = String::from_utf16_lossy(
            &p.szExeFile[..p
                .szExeFile
                .iter()
                .position(|&x| x == 0)
                .unwrap_or(p.szExeFile.len())],
        );
        if find::fuzzy(&exe, q) {
            if let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                let mut m = PROCESS_MEMORY_COUNTERS_EX::default();
                if GetProcessMemoryInfo(
                    h,
                    (&mut m as *mut PROCESS_MEMORY_COUNTERS_EX).cast(),
                    std::mem::size_of_val(&m) as u32,
                )
                .is_ok()
                {
                    let mb = m.PrivateUsage as f32 / 1048576.;
                    rows.push((
                        m.PrivateUsage,
                        Row(
                            format!("{mb:.1} МиБ · {exe}   PID {pid}"),
                            Action::Process(pid),
                        ),
                    ));
                }
                let _ = CloseHandle(h);
            }
        }
        ok = Process32NextW(snap, &mut p);
    }
    let _ = CloseHandle(snap);
    rows.sort_by_key(|r| std::cmp::Reverse(r.0));
    rows.into_iter().take(128).map(|p| p.1).collect()
}
unsafe fn session_list() -> Result<IAudioSessionEnumerator> {
    let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let device = devices.GetDefaultAudioEndpoint(eRender, eMultimedia)?;
    let manager: IAudioSessionManager2 = device.Activate(CLSCTX_ALL, None)?;
    manager.GetSessionEnumerator()
}
pub(super) unsafe fn audio(q: &str) -> Vec<Row> {
    let mut rows = vec![];
    if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
        return rows;
    }
    if let Ok(list) = session_list() {
        for i in 0..list.GetCount().unwrap_or_default() {
            let Ok(control) = list.GetSession(i) else {
                continue;
            };
            let Ok(v) = control.cast::<ISimpleAudioVolume>() else {
                continue;
            };
            let Ok(pid) = control
                .cast::<IAudioSessionControl2>()
                .and_then(|c| c.GetProcessId())
            else {
                continue;
            };
            let name = crate::sys_controls::get_process_exe_path(pid)
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .unwrap_or_else(|| format!("Система · {pid}"));
            if find::fuzzy(&name, q) {
                let level = v.GetMasterVolume().unwrap_or_default() * 100.;
                rows.push(Row(
                    format!("{name} · {level:.0}%    Enter изменить"),
                    Action::Volume(pid),
                ));
            }
        }
    }
    CoUninitialize();
    rows
}
pub(super) unsafe fn volume(hwnd: HWND, pid: u32) {
    let Ok(menu) = CreatePopupMenu() else { return };
    for i in 0..=10 {
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            i + 1,
            &HSTRING::from(format!("{}%", i * 10)),
        );
    }
    let mut pos = POINT::default();
    let _ = GetCursorPos(&mut pos);
    let choice = TrackPopupMenu(
        menu,
        TPM_RETURNCMD | TPM_RIGHTBUTTON,
        pos.x,
        pos.y,
        0,
        hwnd,
        None,
    )
    .0;
    let _ = DestroyMenu(menu);
    if choice == 0 || CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
        return;
    }
    if let Ok(list) = session_list() {
        for i in 0..list.GetCount().unwrap_or_default() {
            let Ok(c) = list.GetSession(i) else { continue };
            if c.cast::<IAudioSessionControl2>()
                .and_then(|c| c.GetProcessId())
                .ok()
                == Some(pid)
            {
                if let Ok(v) = c.cast::<ISimpleAudioVolume>() {
                    let _ = v.SetMasterVolume((choice - 1) as f32 / 10., std::ptr::null());
                }
            }
        }
    }
    CoUninitialize();
}
#[derive(Default)]
pub(super) struct Net {
    last: Option<(Instant, u64, u64)>,
    samples: std::collections::VecDeque<u64>,
}
impl Net {
    pub unsafe fn sample(&mut self) -> Option<String> {
        let mut table = std::ptr::null_mut();
        if GetIfTable2(&mut table) != ERROR_SUCCESS || table.is_null() {
            return None;
        }
        let mut rx = 0;
        let mut tx = 0;
        for v in std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize) {
            if v.OperStatus.0 == 1 && v.Type != 24 {
                rx += v.InOctets;
                tx += v.OutOctets;
            }
        }
        FreeMibTable(table.cast());
        let (last, a, b) = self.last.replace((Instant::now(), rx, tx))?;
        let sec = last.elapsed().as_secs_f64().max(0.01);
        let down = rx.saturating_sub(a) as f64 / 1024. / sec;
        let up = tx.saturating_sub(b) as f64 / 1024. / sec;
        if self.samples.len() == 30 {
            self.samples.pop_front();
        }
        self.samples.push_back((down + up) as u64);
        let max = (*self.samples.iter().max().unwrap_or(&1)).max(1);
        let chart: String = self
            .samples
            .iter()
            .map(|n| ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'][(n.saturating_mul(7) / max) as usize])
            .collect();
        Some(format!("↓ {down:.0} КиБ/с   ↑ {up:.0} КиБ/с     {chart}"))
    }
}
#[test]
#[ignore]
fn dashboard_probe() {
    unsafe {
        let mut net = Net::default();
        let _ = net.sample();
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(net.sample().is_some());
        assert!(!processes("").is_empty());
        let _ = audio("");
        assert!(!windows_view::monitors().is_empty());
    }
}
