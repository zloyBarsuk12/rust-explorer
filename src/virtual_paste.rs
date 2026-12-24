//! Virtual files (including RDP) have descriptors and indexed streams, not
//! local paths. Hand the original object to the destination's Windows shell
//! handler so Windows owns streaming, naming conflicts and cancellation.
use std::path::Path;
use windows::{
    core::{Result, HSTRING},
    Win32::{
        Foundation::*,
        System::{
            Com::IDataObject,
            DataExchange::{
                GetClipboardSequenceNumber, IsClipboardFormatAvailable, RegisterClipboardFormatW,
            },
            Ole::*,
            SystemServices::{MK_CONTROL, MK_LBUTTON},
        },
        UI::Shell::*,
    },
};

pub fn available() -> bool {
    unsafe {
        [CFSTR_FILEDESCRIPTORW, CFSTR_FILEDESCRIPTORA]
            .iter()
            .any(|&name| {
                let id = RegisterClipboardFormatW(name);
                id != 0 && IsClipboardFormatAvailable(id).is_ok()
            })
    }
}

struct Apartment;
impl Apartment {
    fn enter() -> Result<Self> {
        unsafe {
            OleInitialize(None)?;
        }
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { OleUninitialize() }
    }
}

fn copy_to(data: &IDataObject, path: &Path, owner: HWND) -> Result<()> {
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None)?;
        let folder: IShellFolder = item.BindToHandler(None, &BHID_SFObject)?;
        let target: IDropTarget = folder.CreateViewObject(owner)?;
        let mut effect = DROPEFFECT_COPY;
        let pt = POINTL::default();
        // A missing mouse button at DragEnter requests the Shell's right-drag menu.
        target.DragEnter(data, MK_CONTROL | MK_LBUTTON, pt, &mut effect)?;
        if effect.0 & DROPEFFECT_COPY.0 == 0 {
            let _ = target.DragLeave();
            return Err(DV_E_FORMATETC.into());
        }
        // Never allow MOVE or LINK, even if the remote source advertises them.
        effect = DROPEFFECT_COPY;
        target.Drop(data, MK_CONTROL, pt, &mut effect)?;
        if effect.0 & DROPEFFECT_COPY.0 == 0 {
            return Err(E_ABORT.into());
        }
        Ok(())
    }
}

pub fn paste(path: &Path, sequence: u32, owner: HWND) -> Result<()> {
    let _sta = Apartment::enter()?;
    for attempt in 0..5 {
        unsafe {
            if sequence != GetClipboardSequenceNumber() || !available() {
                return Err(CLIPBRD_E_BAD_DATA.into());
            }
            match OleGetClipboard() {
                Ok(data) => {
                    if sequence != GetClipboardSequenceNumber() {
                        return Err(CLIPBRD_E_BAD_DATA.into());
                    }
                    return copy_to(&data, path, owner);
                }
                Err(e) if attempt < 4 && e.code() == CLIPBRD_E_CANT_OPEN => {
                    std::thread::sleep(std::time::Duration::from_millis(40));
                }
                Err(e) => return Err(e),
            }
        }
    }
    Err(CLIPBRD_E_CANT_OPEN.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        mem::{size_of, ManuallyDrop},
    };
    use windows::{
        core::{implement, HRESULT},
        Win32::System::{Com::*, Memory::*},
    };
    const FILES: [(&str, &[u8]); 5] = [
        ("отчёт.txt", b"remote file"),
        ("second.bin", b"\x00\x01\xff"),
        ("empty.txt", b""),
        ("folder", b""),
        (r"folder\nested.txt", b"inside"),
    ];

    #[implement(IDataObject)]
    struct RemoteFiles;
    fn formats() -> [FORMATETC; 2] {
        let f = |name, medium: TYMED, lindex| FORMATETC {
            cfFormat: unsafe { RegisterClipboardFormatW(name) } as u16,
            dwAspect: DVASPECT_CONTENT.0,
            lindex,
            tymed: medium.0 as u32,
            ..Default::default()
        };
        [
            f(CFSTR_FILEDESCRIPTORW, TYMED_HGLOBAL, -1),
            f(CFSTR_FILECONTENTS, TYMED_ISTREAM, 0),
        ]
    }
    impl IDataObject_Impl for RemoteFiles_Impl {
        fn GetData(&self, req: *const FORMATETC) -> Result<STGMEDIUM> {
            self.QueryGetData(req).ok()?;
            unsafe {
                let [desc, contents] = formats();
                if (*req).cfFormat == desc.cfFormat {
                    let bytes = 4 + FILES.len() * size_of::<FILEDESCRIPTORW>();
                    let block = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes)?;
                    let ptr = GlobalLock(block).cast::<u32>();
                    if ptr.is_null() {
                        let _ = GlobalFree(block);
                        return Err(E_OUTOFMEMORY.into());
                    }
                    ptr.write(FILES.len() as u32);
                    for (i, (name, body)) in FILES.iter().enumerate() {
                        let mut buf = [0u16; 260];
                        for (out, ch) in buf.iter_mut().zip(name.encode_utf16()) {
                            *out = ch
                        }
                        let d = FILEDESCRIPTORW {
                            dwFlags: (FD_ATTRIBUTES.0 | FD_FILESIZE.0) as u32,
                            dwFileAttributes: if *name == "folder" { 16 } else { 128 },
                            nFileSizeLow: body.len() as u32,
                            cFileName: buf,
                            ..Default::default()
                        };
                        ptr.add(1)
                            .cast::<FILEDESCRIPTORW>()
                            .add(i)
                            .write_unaligned(d);
                    }
                    let _ = GlobalUnlock(block);
                    Ok(STGMEDIUM {
                        tymed: desc.tymed,
                        u: STGMEDIUM_0 { hGlobal: block },
                        ..Default::default()
                    })
                } else {
                    let (_, body) = FILES.get((*req).lindex as usize).ok_or(DV_E_LINDEX)?;
                    let stream = SHCreateMemStream(Some(body)).ok_or(E_OUTOFMEMORY)?;
                    Ok(STGMEDIUM {
                        tymed: contents.tymed,
                        u: STGMEDIUM_0 {
                            pstm: ManuallyDrop::new(Some(stream)),
                        },
                        ..Default::default()
                    })
                }
            }
        }
        fn QueryGetData(&self, req: *const FORMATETC) -> HRESULT {
            let Some(f) = (unsafe { req.as_ref() }) else {
                return E_POINTER;
            };
            if formats()
                .iter()
                .any(|x| x.cfFormat == f.cfFormat && x.tymed & f.tymed != 0)
            {
                S_OK
            } else {
                DV_E_FORMATETC
            }
        }
        fn EnumFormatEtc(&self, d: u32) -> Result<IEnumFORMATETC> {
            if d != DATADIR_GET.0 as u32 {
                return Err(E_NOTIMPL.into());
            }
            unsafe { SHCreateStdEnumFmtEtc(&formats()) }
        }
        fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, _: *mut FORMATETC) -> HRESULT {
            E_NOTIMPL
        }
        fn SetData(&self, _: *const FORMATETC, _: *const STGMEDIUM, _: BOOL) -> Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Option<&IAdviseSink>) -> Result<u32> {
            Err(E_NOTIMPL.into())
        }
        fn DUnadvise(&self, _: u32) -> Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> {
            Err(E_NOTIMPL.into())
        }
    }
    #[test]
    #[ignore = "requires a virtual file selection on the live Windows clipboard"]
    fn opt_in_check_formats_only() {
        if std::env::var_os("RUST_CHECK_VIRTUAL_FORMATS").is_none() {
            return;
        }
        let _sta = Apartment::enter().unwrap();
        assert!(available() && crate::ops::clipboard_has_files());
        unsafe {
            let seq = GetClipboardSequenceNumber();
            let data = OleGetClipboard().unwrap();
            assert_eq!(seq, GetClipboardSequenceNumber());
            let temp = std::env::temp_dir();
            let item: IShellItem =
                SHCreateItemFromParsingName(&HSTRING::from(temp.as_os_str()), None).unwrap();
            let folder: IShellFolder = item.BindToHandler(None, &BHID_SFObject).unwrap();
            let target: IDropTarget = folder.CreateViewObject(HWND::default()).unwrap();
            let mut effect = DROPEFFECT_COPY;
            target
                .DragEnter(
                    &data,
                    MK_CONTROL | MK_LBUTTON,
                    POINTL::default(),
                    &mut effect,
                )
                .unwrap();
            target.DragLeave().unwrap();
            assert_eq!(effect.0 & DROPEFFECT_COPY.0, DROPEFFECT_COPY.0);
            assert_eq!(seq, GetClipboardSequenceNumber());
            println!("Shell accepts clipboard for COPY. Left without dropping.");
        }
    }
    #[test]
    fn paste_multiple_streams_without_local_paths() {
        let _sta = Apartment::enter().unwrap();
        let data: IDataObject = RemoteFiles.into();
        let dir = std::env::temp_dir().join(format!(
            "virtual-paste-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        copy_to(&data, &dir, HWND::default()).unwrap();
        for (name, expected) in FILES {
            if name == "folder" {
                assert!(dir.join(name).is_dir());
                continue;
            }
            assert_eq!(fs::read(dir.join(name)).unwrap(), expected);
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
