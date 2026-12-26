use super::*;
use windows::{
    core::{w, HSTRING, PCWSTR},
    Win32::{
        NetworkManagement::IpHelper::*,
        Security::WinTrust::*,
        System::{EventLog::*, SystemInformation::GetLocalTime},
    },
};
pub(super) fn time() -> String {
    let v = unsafe { GetLocalTime() };
    format!(
        "{:02}.{:02} {:02}:{:02}:{:02}",
        v.wDay, v.wMonth, v.wHour, v.wMinute, v.wSecond
    )
}

// Windows owner-PID tables contain a count followed by 4-byte aligned rows.
pub(super) fn snapshot() -> (HashSet<Key>, bool) {
    let mut keys = HashSet::new();
    let mut failed = false;
    for (family, tcp) in [(2, true), (23, true), (2, false), (23, false)] {
        let mut buffer = vec![0u32; 1024];
        let mut ok = false;
        for _ in 0..3 {
            let mut size = (buffer.len() * 4) as u32;
            let ptr = Some(buffer.as_mut_ptr().cast());
            let result = unsafe {
                if tcp {
                    GetExtendedTcpTable(ptr, &mut size, false, family, TCP_TABLE_OWNER_PID_ALL, 0)
                } else {
                    GetExtendedUdpTable(ptr, &mut size, false, family, UDP_TABLE_OWNER_PID, 0)
                }
            };
            if result == 122 && size <= 4 * 1024 * 1024 {
                buffer.resize(size as usize / 4 + 256, 0);
                continue;
            }
            if result != 0 {
                break;
            }
            ok = true;
            macro_rules! read_rows {
                ($ty:ty,$row:ident,$item:expr) => {{
                    let available = (buffer.len() - 1) * 4 / std::mem::size_of::<$ty>();
                    let n = (buffer[0] as usize).min(available);
                    let records = unsafe {
                        std::slice::from_raw_parts(buffer.as_ptr().add(1).cast::<$ty>(), n)
                    };
                    for $row in records {
                        if keys.len() >= MAX_ACTIVE {
                            break;
                        }
                        let key = $item;
                        keys.insert(key);
                    }
                }};
            }
            let v4 = |addr: u32, port: u32| {
                SocketAddr::new(IpAddr::from(addr.to_ne_bytes()), u16::from_be(port as u16))
            };
            let v6 = |addr: [u8; 16], port: u32, zone: u32| {
                SocketAddr::V6(std::net::SocketAddrV6::new(
                    addr.into(),
                    u16::from_be(port as u16),
                    0,
                    zone,
                ))
            };
            match (family, tcp) {
                (2, true) => read_rows!(MIB_TCPROW_OWNER_PID, r, {
                    if !matches!(r.dwState, 2 | 5) {
                        continue;
                    }
                    Key {
                        pid: r.dwOwningPid,
                        local: v4(r.dwLocalAddr, r.dwLocalPort),
                        peer: (r.dwState == 5).then(|| v4(r.dwRemoteAddr, r.dwRemotePort)),
                        udp: false,
                    }
                }),
                (_, true) => read_rows!(MIB_TCP6ROW_OWNER_PID, r, {
                    if !matches!(r.dwState, 2 | 5) {
                        continue;
                    }
                    Key {
                        pid: r.dwOwningPid,
                        local: v6(r.ucLocalAddr, r.dwLocalPort, r.dwLocalScopeId),
                        peer: (r.dwState == 5)
                            .then(|| v6(r.ucRemoteAddr, r.dwRemotePort, r.dwRemoteScopeId)),
                        udp: false,
                    }
                }),
                (2, false) => read_rows!(
                    MIB_UDPROW_OWNER_PID,
                    r,
                    Key {
                        pid: r.dwOwningPid,
                        local: v4(r.dwLocalAddr, r.dwLocalPort),
                        peer: None,
                        udp: true
                    }
                ),
                _ => read_rows!(
                    MIB_UDP6ROW_OWNER_PID,
                    r,
                    Key {
                        pid: r.dwOwningPid,
                        local: v6(r.ucLocalAddr, r.dwLocalPort, r.dwLocalScopeId),
                        peer: None,
                        udp: true
                    }
                ),
            }
            break;
        }
        failed |= !ok;
    }
    (keys, failed)
}

struct Event(EVT_HANDLE);
impl Drop for Event {
    fn drop(&mut self) {
        unsafe {
            let _ = EvtClose(self.0);
        }
    }
}
fn field<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let after = xml
        .split_once(&format!("Name='{name}'"))
        .or_else(|| xml.split_once(&format!("Name=\"{name}\"")))?
        .1;
    Some(after.split_once('>')?.1.split_once('<')?.0)
}
fn parse_event(xml: &str) -> Option<Row> {
    let data = |name| field(xml, name);
    let src = SocketAddr::new(
        data("SourceAddress")?.parse().ok()?,
        data("SourcePort")?.parse().ok()?,
    );
    let dst = SocketAddr::new(
        data("DestAddress")?.parse().ok()?,
        data("DestPort")?.parse().ok()?,
    );
    let (local, peer, kind) = match data("Direction")? {
        "%%14592" => (dst, src, Kind::DeniedIn),
        "%%14593" => (src, dst, Kind::DeniedOut),
        _ => return None,
    };
    let pid = data("ProcessID")
        .or_else(|| data("ProcessId"))
        .unwrap_or("0");
    let pid = pid
        .parse()
        .or_else(|_| u32::from_str_radix(pid.trim_start_matches("0x"), 16))
        .unwrap_or_default();
    let udp = match data("Protocol")? {
        "6" => false,
        "17" => true,
        _ => return None,
    };
    let path = data("Application")?.replace("&amp;", "&").into();
    Some(Row {
        key: Key {
            pid,
            local,
            peer: Some(peer),
            udp,
        },
        kind,
        path,
        id: 0,
        time: time(),
        reason: "",
    })
}
pub(super) fn blocked(last: &mut u64) -> Option<Vec<Row>> {
    unsafe {
        let query = Event(
            EvtQuery(
                None,
                w!("Security"),
                w!("*[System[(EventID=5157) and TimeCreated[timediff(@SystemTime) <= 15000]]]"),
                EvtQueryChannelPath.0 | EvtQueryReverseDirection.0,
            )
            .ok()?,
        );
        let mut output = vec![];
        let mut high = *last;
        for _ in 0..128 {
            let mut handle = [0isize];
            let mut n = 0;
            if let Err(e) = EvtNext(query.0, &mut handle, 100, 0, &mut n) {
                if e.code().0 as u32 == 0x80070103 {
                    break;
                }
                return None;
            }
            if n == 0 {
                break;
            }
            let event = Event(EVT_HANDLE(handle[0]));
            let (mut bytes, mut count) = (0, 0);
            let mut buf = vec![0u16; 8192];
            EvtRender(
                None,
                event.0,
                EvtRenderEventXml.0,
                16384,
                Some(buf.as_mut_ptr().cast()),
                &mut bytes,
                &mut count,
            )
            .ok()?;
            let xml = String::from_utf16_lossy(&buf[..(bytes as usize / 2).min(buf.len())]);
            let id = xml
                .split_once("<EventRecordID>")?
                .1
                .split_once('<')?
                .0
                .parse::<u64>()
                .ok()?;
            if id <= *last {
                break;
            }
            high = high.max(id);
            if let Some(row) = parse_event(&xml) {
                output.push(row)
            }
        }
        *last = high;
        output.reverse();
        Some(output)
    }
}

fn signature(file: &str) -> String {
    if !std::path::Path::new(file).is_absolute() || file.starts_with(r"\\") {
        return "—".into();
    }
    unsafe {
        let name = HSTRING::from(file);
        let mut info = WINTRUST_FILE_INFO {
            cbStruct: std::mem::size_of::<WINTRUST_FILE_INFO>() as u32,
            pcwszFilePath: PCWSTR(name.as_ptr()),
            ..Default::default()
        };
        let mut data = WINTRUST_DATA {
            cbStruct: std::mem::size_of::<WINTRUST_DATA>() as u32,
            dwUIChoice: WTD_UI_NONE,
            dwUnionChoice: WTD_CHOICE_FILE,
            dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL,
            dwStateAction: WTD_STATEACTION_VERIFY,
            ..Default::default()
        };
        data.Anonymous.pFile = &mut info;
        let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
        let rc = WinVerifyTrust(
            HWND(-1isize as *mut _),
            &mut action,
            (&mut data as *mut WINTRUST_DATA).cast(),
        );
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        WinVerifyTrust(
            HWND(-1isize as *mut _),
            &mut action,
            (&mut data as *mut WINTRUST_DATA).cast(),
        );
        match rc as u32 {
            0 => t("действительна", "valid").into(),
            0x800B0100 => t("нет встроенной подписи", "no embedded signature").into(),
            n => format!("{} 0x{n:08X}", t("не подтверждена", "unverified")),
        }
    }
}
pub(super) fn details(r: &Row, dns: bool) -> String {
    let mut out = format!("{} · {}", t("Подпись", "Signature"), signature(&r.path));
    if let Some(ip) = r.key.peer.map(|s| s.ip()) {
        if dns {
            let host = dns_lookup::lookup_addr(&ip).unwrap_or_else(|_| "—".into());
            out.push_str(&format!("    PTR · {host}"));
        }
        let db = |f: &str| maxminddb::Reader::open_readfile(folder().join(f)).ok();
        if let Some(country) = db("GeoLite2-Country.mmdb").as_ref().and_then(|d| {
            d.lookup(ip)
                .ok()?
                .decode::<maxminddb::geoip2::Country>()
                .ok()??
                .country
                .iso_code
                .map(str::to_owned)
        }) {
            out.push_str(&format!("    {country}"));
        }
        if let Some(asn) = db("GeoLite2-ASN.mmdb") {
            if let Some(a) = asn
                .lookup(ip)
                .ok()
                .and_then(|v| v.decode::<maxminddb::geoip2::Asn>().ok().flatten())
            {
                out.push_str(&format!(
                    "    AS{} · {}",
                    a.autonomous_system_number.unwrap_or_default(),
                    a.autonomous_system_organization.unwrap_or("—")
                ));
            }
        }
    }
    out
}
#[test]
fn parse_block() {
    let xml="<Data Name='Direction'>%%14592</Data><Data Name='ProcessID'>0x2a</Data><Data Name='Protocol'>6</Data><Data Name='Application'>demo</Data><Data Name='SourceAddress'>2001:db8::1</Data><Data Name='DestAddress'>2001:db8::2</Data><Data Name='SourcePort'>65000</Data><Data Name='DestPort'>445</Data>";
    let r = parse_event(xml).unwrap();
    assert_eq!(r.kind, Kind::DeniedIn);
    assert_eq!(r.key.pid, 42);
    assert_eq!(r.service(), "SMB");
    assert_eq!(
        parse_event(&xml.replace("14592", "14593")).unwrap().kind,
        Kind::DeniedOut
    );
    assert!(parse_event("").is_none())
}
