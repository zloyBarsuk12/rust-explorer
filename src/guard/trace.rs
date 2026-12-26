use super::*;
use std::mem::size_of;
use windows::{
    core::{w, PWSTR},
    Win32::System::{Com::CoCreateGuid, Diagnostics::Etw::*},
};

type Batch = (Vec<(Key, Kind)>, HashMap<u32, (u64, u64)>, u64);
type Stream = Arc<Mutex<Batch>>;
#[repr(C)]
struct Properties {
    header: EVENT_TRACE_PROPERTIES,
    strings: [u16; 1024],
}
pub(super) struct Session {
    control: CONTROLTRACE_HANDLE,
    reader: PROCESSTRACE_HANDLE,
    props: Box<Properties>,
    thread: Option<std::thread::JoinHandle<()>>,
    stream: Stream,
}
impl Session {
    pub(super) fn start() -> Option<Self> {
        unsafe {
            let mut p = Box::new(Properties {
                header: Default::default(),
                strings: [0; 1024],
            });
            let h = &mut p.header;
            h.Wnode.BufferSize = size_of::<Properties>() as u32;
            h.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
            h.Wnode.Guid = CoCreateGuid().ok()?;
            h.Wnode.ClientContext = 1;
            h.LoggerNameOffset = size_of::<EVENT_TRACE_PROPERTIES>() as u32;
            h.BufferSize = 64;
            h.FlushTimer = 1;
            h.LogFileMode = EVENT_TRACE_REAL_TIME_MODE | EVENT_TRACE_SYSTEM_LOGGER_MODE;
            h.EnableFlags = EVENT_TRACE_FLAG_NETWORK_TCPIP;
            let mut control = CONTROLTRACE_HANDLE::default();
            let name = w!("RustExplorer.RustGuard.Network");
            if StartTraceW(&mut control, name, h).0 != 0 {
                return None;
            }
            let stream: Stream = Default::default();
            let mut s = Self {
                control,
                reader: PROCESSTRACE_HANDLE { Value: u64::MAX },
                props: p,
                thread: None,
                stream: stream.clone(),
            };
            let mut input = EVENT_TRACE_LOGFILEW::default();
            input.LoggerName = PWSTR(name.0.cast_mut());
            input.Anonymous1.ProcessTraceMode =
                PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
            input.Anonymous2.EventRecordCallback = Some(callback);
            input.Context = Arc::as_ptr(&stream).cast_mut().cast();
            let reader = OpenTraceW(&mut input);
            if reader.Value == u64::MAX {
                return None;
            }
            s.reader = reader;
            s.thread = Some(
                std::thread::Builder::new()
                    .name("guard-etw".into())
                    .spawn(move || {
                        let _ = ProcessTrace(&[reader], None, None);
                        drop(stream);
                    })
                    .ok()?,
            );
            Some(s)
        }
    }
    pub(super) fn drain(&mut self) -> Batch {
        std::mem::take(&mut *self.stream.lock().unwrap())
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        unsafe {
            let _ = ControlTraceW(
                self.control,
                None,
                &mut self.props.header,
                EVENT_TRACE_CONTROL_STOP,
            );
            if self.reader.Value != u64::MAX {
                let _ = CloseTrace(self.reader);
            }
            if let Some(h) = self.thread.take() {
                let _ = h.join();
            }
        }
    }
}
unsafe extern "system" fn callback(ptr: *mut EVENT_RECORD) {
    let Some(e) = ptr.as_ref() else { return };
    if e.UserData.is_null() || e.UserContext.is_null() || e.EventHeader.EventDescriptor.Version < 2
    {
        return;
    }
    let id = e.EventHeader.ProviderId;
    if id != TcpIpGuid && id != UdpIpGuid {
        return;
    }
    let bytes = std::slice::from_raw_parts(e.UserData.cast::<u8>(), usize::from(e.UserDataLength));
    let state = &*e.UserContext.cast::<Mutex<Batch>>();
    if let Ok(mut batch) = state.lock() {
        parse(
            &mut batch,
            bytes,
            e.EventHeader.EventDescriptor.Opcode,
            id == UdpIpGuid,
        );
    }
}
fn parse(batch: &mut Batch, b: &[u8], op: u8, udp: bool) {
    if b.len() < 8 {
        return;
    }
    let pid = u32::from_le_bytes(b[0..4].try_into().unwrap());
    let len = u32::from_le_bytes(b[4..8].try_into().unwrap()) as u64;
    match op {
        10 | 11 | 26 | 27 => {
            if batch.1.len() >= 4096 && !batch.1.contains_key(&pid) {
                batch.2 += 1;
                return;
            }
            let entry = batch.1.entry(pid).or_default();
            if matches!(op, 10 | 26) {
                entry.1 += len
            } else {
                entry.0 += len
            }
        }
        12 | 15 | 28 | 31 if !udp => {
            let v6 = op >= 28;
            let width = if v6 { 16 } else { 4 };
            let ports = 8 + 2 * width;
            if b.len() < ports + 4 {
                return;
            }
            let addr = |i: usize| {
                let pos = 8 + i * width;
                let ip = if v6 {
                    IpAddr::from(<[u8; 16]>::try_from(&b[pos..pos + 16]).unwrap())
                } else {
                    IpAddr::from(<[u8; 4]>::try_from(&b[pos..pos + 4]).unwrap())
                };
                let port = ports + 2 * i;
                SocketAddr::new(ip, u16::from_be_bytes([b[port], b[port + 1]]))
            };
            let inbound = matches!(op, 15 | 31);
            let (local, remote) = if inbound {
                (addr(0), addr(1))
            } else {
                (addr(1), addr(0))
            };
            if batch.0.len() < 1024 {
                batch.0.push((
                    Key {
                        pid,
                        local,
                        peer: Some(remote),
                        udp: false,
                    },
                    if inbound { Kind::In } else { Kind::Out },
                ))
            } else {
                batch.2 += 1;
            }
        }
        _ => {}
    }
}
#[test]
fn separate_accept_send_and_connect() {
    let mut b = [0; 20];
    b[0] = 42;
    b[4] = 58;
    b[16..18].copy_from_slice(&3389u16.to_be_bytes());
    let mut data = Batch::default();
    for op in [10, 11, 12, 15] {
        parse(&mut data, &b, op, false)
    }
    assert_eq!(data.1[&42], (58, 58));
    assert_eq!(data.0[0].1, Kind::Out);
    assert_eq!(data.0[1].1, Kind::In);
    assert_eq!(data.0[1].0.local.port(), 3389);
    parse(&mut data, &b[..10], 15, false);
    assert_eq!(data.0.len(), 2);
}
